//! Building the command line and environment for a launched harness.
//!
//! Every executor is an explicit allowlist entry keyed by `EngineId`. The
//! argv never carries a permission-bypass flag, and the child environment is
//! built from an allowlist of variable names, never a denylist.
//!
//! Argv shape is hardened structurally: option values use the attached
//! `--flag=value` form, and a positional prompt always follows `--`, so no
//! user-supplied text can be read as an option.
//!
//! On Windows an npm-installed engine is a `.cmd` shim; govrun never runs it
//! through `cmd.exe` (the prompt is user text and cmd.exe quoting cannot be
//! made safe). It reads the shim's JS entry and runs `node.exe <script>`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use govrun_core::{EngineId, Error, Result, Visibility};
use uuid::Uuid;

use crate::Detected;
use crate::wiring::{self, UserConfigSources, Wiring};

/// Everything govrun knows about one launch before building its command line.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub task_id: Uuid,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub prompt: Option<String>,
    /// The govrun binary the harness calls back into for hook relay.
    pub govrun_bin: PathBuf,
    /// A private per-task directory for generated files such as settings.
    pub task_dir: PathBuf,
    pub non_interactive: bool,
    /// govrun's stable per-install engine assets directory,
    /// `<data_local_dir>/govrun/engines`.
    pub engines_dir: PathBuf,
    /// Where the user's own harness configuration lives. Read only.
    pub user_config: UserConfigSources,
    /// Extra `GOVRUN_*` variables for the child, such as `GOVRUN_APP_URL`
    /// when the app is connected. Names without the prefix are ignored.
    pub extra_env: Vec<(String, String)>,
    /// The agent's name, passed to the native harness.
    pub name: Option<String>,
    /// `--enforce`: the native harness stops denied calls and pauses asked
    /// ones. The launched harnesses ignore it.
    pub enforce: bool,
}

/// A fully built launch: the argv, the child environment, and how much of
/// the session govrun will be able to see.
#[derive(Debug, Clone)]
pub struct Launch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub visibility: Visibility,
    /// One-line informational notices to show before the harness starts,
    /// such as Codex not having trusted govrun's hooks yet.
    pub notices: Vec<String>,
}

/// Arguments that would weaken or skip the harness's own permission prompts.
/// govrun never passes any of them, under any configuration.
pub const FORBIDDEN_ARGS: &[&str] = &[
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--full-auto",
    "--yolo",
    "--approval-mode",
    "--yes",
    "-y",
    "--auto-approve",
    "--no-confirm",
    "--permission-mode",
    "--allow-dangerously-skip-permissions",
    "--ask-for-approval",
    "-a",
    "--sandbox",
    "-s",
    "-c",
    "--config",
    "--allowedTools",
    "--allowed-tools",
    "--add-dir",
    "--dangerously-bypass-hook-trust",
];

/// Claude Code hook events govrun subscribes to in launched sessions.
pub const CLAUDE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
];

/// Seconds the harness waits for one hook-relay call before moving on.
const HOOK_TIMEOUT_SECS: u64 = 10;

const ALLOWED_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "LANG",
    "TMPDIR",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "SSH_AUTH_SOCK",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CONFIG_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "TZ",
];

/// Prefixes passed through from the parent. `SECUREVECTOR_` variables,
/// including an API key when one is set, reach the child because the hook
/// relay it spawns needs them to talk to the app; this is the same exposure
/// the Guard plugins have. A file-based handoff is a later improvement.
const ALLOWED_ENV_PREFIXES: &[&str] = &[
    "LC_",
    "ANTHROPIC_",
    "OPENAI_",
    "GOOGLE_",
    "AWS_",
    "CLOUD_ML_",
    "GOVRUN_",
    "SECUREVECTOR_",
];

/// Dropped even when a prefix or name rule would allow them: the first two
/// mark the parent as running inside another harness session; the govrun
/// ones are per-task and come only from the launcher's inject list, never
/// from the parent shell; the config-root variables are replaced by the
/// govrun-owned roots the hooks are wired into.
const ALWAYS_DROPPED_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "GOVRUN_APP_URL",
    "GOVRUN_ENGINE",
    "GOVRUN_BIN",
    "CODEX_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_CONFIG_CONTENT",
    "OPENCODE_PERMISSION",
    "GEMINI_CLI_HOME",
    "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
    "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
];

/// Per-task govrun variables (`GOVRUN_TASK_ID`, `GOVRUN_TASK_DIR`,
/// `GOVRUN_TASK_GUARD`), never inherited from the parent shell.
const ALWAYS_DROPPED_ENV_PREFIX: &str = "GOVRUN_TASK_";

/// Engine-specific variable names passed through from the parent, named
/// one by one: credentials and harmless preferences only. Anything that can
/// replace the engine's config or permissions (see `ALWAYS_DROPPED_ENV`)
/// is never on these lists.
fn extra_env_names(engine: EngineId) -> &'static [&'static str] {
    match engine {
        EngineId::OpenCode => &[
            "OPENCODE_API_KEY",
            "OPENCODE_DISABLE_AUTOUPDATE",
            "OPENCODE_DISABLE_TERMINAL_TITLE",
            "OPENCODE_DISABLE_LSP_DOWNLOAD",
        ],
        EngineId::Gemini => &["GEMINI_API_KEY", "GEMINI_MODEL"],
        EngineId::Native => &["NO_COLOR"],
        EngineId::ClaudeCode | EngineId::Codex => &[],
    }
}

/// Windows system variables a child needs to run at all (without
/// `SYSTEMROOT` even Node's networking fails). Matched upper-cased, since
/// Windows variable names are case-insensitive (`Path` is common).
#[cfg(not(unix))]
const WINDOWS_ENV_NAMES: &[&str] = &[
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "TEMP",
    "TMP",
    "COMPUTERNAME",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "WT_SESSION",
    "WT_PROFILE_ID",
];

#[cfg(unix)]
fn env_allowed(engine: EngineId, name: &str) -> bool {
    env_allowed_exact(engine, name)
}

#[cfg(not(unix))]
fn env_allowed(engine: EngineId, name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if WINDOWS_ENV_NAMES.contains(&upper.as_str()) {
        return true;
    }
    // Where Claude Code finds Git Bash, which it runs hooks with on Windows.
    if engine == EngineId::ClaudeCode && upper == "CLAUDE_CODE_GIT_BASH_PATH" {
        return true;
    }
    env_allowed_exact(engine, &upper)
}

fn env_allowed_exact(engine: EngineId, name: &str) -> bool {
    if ALWAYS_DROPPED_ENV.contains(&name) || name.starts_with(ALWAYS_DROPPED_ENV_PREFIX) {
        return false;
    }
    ALLOWED_ENV_NAMES.contains(&name)
        || ALLOWED_ENV_PREFIXES.iter().any(|p| name.starts_with(p))
        || extra_env_names(engine).contains(&name)
}

/// The launcher's extra variables pass the same drop rules as inherited
/// ones: `GOVRUN_` names only, never a per-task `GOVRUN_TASK_` name or an
/// always-dropped name, except `GOVRUN_APP_URL`, which extras exist to carry.
fn extra_env_allowed(name: &str) -> bool {
    name.starts_with("GOVRUN_")
        && !name.starts_with(ALWAYS_DROPPED_ENV_PREFIX)
        && (name == "GOVRUN_APP_URL" || !ALWAYS_DROPPED_ENV.contains(&name))
}

/// Builds the child environment: allowlisted parent variables, then the
/// injected variables (which replace any parent value of the same name).
pub fn child_env(
    engine: EngineId,
    parent: &[(String, String)],
    inject: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = parent
        .iter()
        .filter(|(k, _)| env_allowed(engine, k))
        .filter(|(k, _)| !inject.iter().any(|(ik, _)| ik == k))
        .cloned()
        .collect();
    out.extend(inject.iter().cloned());
    out
}

/// Returns the first option (an argv element before any `--`) that is, or
/// sets, a forbidden argument. Elements after `--` are positional text.
pub fn forbidden_arg(argv: &[String]) -> Option<&str> {
    argv.iter().take_while(|a| *a != "--").find_map(|a| {
        FORBIDDEN_ARGS
            .iter()
            .find(|f| {
                a == **f
                    || a.strip_prefix(**f)
                        .is_some_and(|rest| rest.starts_with('='))
            })
            .copied()
    })
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The Claude Code settings document that wires every subscribed hook event
/// to `govrun hook-relay`.
pub fn claude_settings(govrun_bin: &Path, task_id: Uuid) -> serde_json::Value {
    let command = format!(
        "{} hook-relay --engine {} --task {}",
        wiring::hook_program(govrun_bin),
        EngineId::ClaudeCode.as_str(),
        task_id
    );
    let mut hooks = serde_json::Map::new();
    for event in CLAUDE_HOOK_EVENTS {
        hooks.insert(
            (*event).to_string(),
            serde_json::json!([{
                "matcher": "",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": HOOK_TIMEOUT_SECS,
                }]
            }]),
        );
    }
    serde_json::json!({ "hooks": hooks })
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    f.write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    Ok(())
}

/// A model name must never be readable as an option.
fn model_arg(model: &str) -> Result<String> {
    if model.is_empty() || model.starts_with('-') {
        return Err(Error::Config(format!("invalid model name '{model}'")));
    }
    Ok(format!("--model={model}"))
}

/// Appends a positional prompt after `--`, so it is never parsed as an option.
fn push_positional_prompt(argv: &mut Vec<String>, prompt: &str) {
    argv.push("--".to_string());
    argv.push(prompt.to_string());
}

/// The error for an engine whose executable cannot be resolved; the same
/// text as for an engine that was never detected.
#[cfg(not(unix))]
fn engine_not_found(engine: &Detected) -> Error {
    Error::Config(format!(
        "engine '{}' was not detected on PATH",
        engine.id.as_str()
    ))
}

/// The leading argv that starts `engine`: its binary on unix and for a
/// native Windows `.exe`; `node.exe <script>` for an npm `.cmd` shim.
#[cfg(unix)]
fn executor_argv(engine: &Detected) -> Result<Vec<String>> {
    Ok(vec![path_str(&engine.path)])
}

#[cfg(not(unix))]
fn executor_argv(engine: &Detected) -> Result<Vec<String>> {
    let is_cmd = engine
        .path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd"));
    if !is_cmd {
        return Ok(vec![path_str(&engine.path)]);
    }
    let (node, script) = shim_executor(&engine.path).ok_or_else(|| engine_not_found(engine))?;
    Ok(vec![path_str(&node), path_str(&script)])
}

/// Resolves an npm `.cmd` shim to (`node.exe` on PATH, the shim's JS entry).
#[cfg(not(unix))]
pub(crate) fn shim_executor(shim: &Path) -> Option<(PathBuf, PathBuf)> {
    let script = npm_shim_script(shim).filter(|p| p.is_absolute())?;
    let node = crate::find_on_path(&["node.exe"]).filter(|p| p.is_absolute())?;
    Some((node, script))
}

/// Reads an npm `.cmd` shim and returns the JS entry it runs: the quoted
/// `%~dp0\node_modules\<pkg>\<path>.js` (or `%dp0%\...`; `.cjs`, `.mjs`)
/// resolved against the shim's directory. The entry must stay under that
/// `node_modules` and exist as a file.
#[cfg(any(not(unix), test))]
pub(crate) fn npm_shim_script(shim: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(shim).ok()?;
    let dir = shim.parent()?;
    text.split('"').skip(1).step_by(2).find_map(|quoted| {
        let rel = ["%~dp0\\", "%dp0%\\", "%~dp0/", "%dp0%/"]
            .iter()
            .find_map(|p| quoted.strip_prefix(p))?;
        let lower = rel.to_ascii_lowercase();
        if ![".js", ".cjs", ".mjs"].iter().any(|x| lower.ends_with(x)) {
            return None;
        }
        let mut parts = rel.split(['\\', '/']);
        if parts.next() != Some("node_modules") {
            return None;
        }
        let mut path = dir.join("node_modules");
        for part in parts {
            if part.is_empty() || part == "." || part == ".." || part.contains(':') {
                return None;
            }
            path.push(part);
        }
        path.is_file().then_some(path)
    })
}

/// Claude Code: hooks are injected through a per-task `--settings` file.
fn claude_code_argv(engine: &Detected, req: &LaunchRequest) -> Result<Vec<String>> {
    let mut argv = executor_argv(engine)?;
    let settings_path = req.task_dir.join("settings.json");
    argv.push(format!("--settings={}", path_str(&settings_path)));
    if let Some(m) = req.model.as_deref().filter(|m| *m != "claude") {
        argv.push(model_arg(m)?);
    }
    if req.non_interactive {
        argv.push("-p".to_string());
    }
    if let Some(p) = &req.prompt {
        push_positional_prompt(&mut argv, p);
    }
    Ok(argv)
}

/// Writes the per-task Claude Code settings file that wires the hook relay.
fn write_claude_settings(req: &LaunchRequest) -> Result<()> {
    wiring::create_private_dir(&req.task_dir)?;
    let settings = claude_settings(&req.govrun_bin, req.task_id);
    write_private_file(
        &req.task_dir.join("settings.json"),
        &serde_json::to_vec_pretty(&settings)?,
    )
}

/// Codex: hooks come from govrun's plugin, registered in the govrun-owned
/// `CODEX_HOME` (see [`wiring::wire_codex`]); the argv carries nothing for
/// it. Non-interactive runs use `codex exec`.
fn codex_argv(engine: &Detected, req: &LaunchRequest) -> Result<Vec<String>> {
    let mut argv = executor_argv(engine)?;
    if req.non_interactive {
        argv.push("exec".to_string());
    }
    if let Some(m) = &req.model {
        argv.push(model_arg(m)?);
    }
    if let Some(p) = &req.prompt {
        push_positional_prompt(&mut argv, p);
    }
    Ok(argv)
}

/// OpenCode: hooks come from govrun's plugin, added through the per-task
/// `OPENCODE_CONFIG` (see [`wiring::wire_opencode`]). Interactively, its positional
/// argument is a project path, so the prompt goes through `--prompt=`.
/// Non-interactive runs use `opencode run`, whose positional is the message.
fn opencode_argv(engine: &Detected, req: &LaunchRequest) -> Result<Vec<String>> {
    let mut argv = executor_argv(engine)?;
    if req.non_interactive {
        argv.push("run".to_string());
    }
    if let Some(m) = &req.model {
        argv.push(model_arg(m)?);
    }
    if let Some(p) = &req.prompt {
        if req.non_interactive {
            push_positional_prompt(&mut argv, p);
        } else {
            argv.push(format!("--prompt={p}"));
        }
    }
    Ok(argv)
}

/// Gemini CLI: hooks come from the govrun-owned `GEMINI_CLI_HOME` (see
/// [`wiring::wire_gemini`]). Flags follow the Gemini CLI documentation; not
/// yet exercised against a live Gemini CLI.
fn gemini_argv(engine: &Detected, req: &LaunchRequest) -> Result<Vec<String>> {
    let mut argv = executor_argv(engine)?;
    if let Some(m) = &req.model {
        argv.push(model_arg(m)?);
    }
    if let Some(p) = &req.prompt {
        if req.non_interactive {
            argv.push(format!("--prompt={p}"));
        } else {
            argv.push(format!("--prompt-interactive={p}"));
        }
    }
    Ok(argv)
}

/// The native harness: govrun itself, as a hidden `harness --child`
/// subcommand that draws its own pane in the PTY and writes the task's
/// audit rows itself. The prompt, when given, follows `--`.
fn native_argv(req: &LaunchRequest) -> Vec<String> {
    let mut argv = vec![
        path_str(&req.govrun_bin),
        "harness".to_string(),
        "--child".to_string(),
        "--task".to_string(),
        req.task_id.to_string(),
    ];
    // `--flag=value`: a value starting with `-` stays a value.
    if let Some(name) = req.name.as_deref().filter(|n| !n.is_empty()) {
        argv.push(format!("--name={name}"));
    }
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(govrun_core::NATIVE_DEFAULT_MODEL);
    argv.push(format!("--model={model}"));
    if req.enforce {
        argv.push("--enforce".to_string());
    }
    if let Some(p) = req.prompt.as_deref().filter(|p| !p.is_empty()) {
        argv.push("--".to_string());
        argv.push(p.to_string());
    }
    argv
}

/// Set only by the launcher, only on the native harness it starts (as
/// an extra, see `extra_env`): never inherited from the parent shell.
pub const AUTO_APPROVE_ENV: &str = "GOVRUN_AUTO_APPROVE";

fn parent_env() -> Vec<(String, String)> {
    inherited(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    )
}

/// The parent's variables a launch may start from: all but
/// [`AUTO_APPROVE_ENV`], which reaches a child only as the launcher's own
/// extra.
fn inherited(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.filter(|(k, _)| k != AUTO_APPROVE_ENV).collect()
}

/// Builds the argv, environment, and visibility for launching `engine`.
pub fn build_launch(engine: &Detected, req: &LaunchRequest) -> Result<Launch> {
    wiring::check_hook_program(&req.govrun_bin)?;
    let visibility = engine.id.visibility();
    let argv = match engine.id {
        EngineId::ClaudeCode => claude_code_argv(engine, req)?,
        EngineId::Codex => codex_argv(engine, req)?,
        EngineId::OpenCode => opencode_argv(engine, req)?,
        EngineId::Gemini => gemini_argv(engine, req)?,
        EngineId::Native => native_argv(req),
    };

    if let Some(bad) = forbidden_arg(&argv) {
        return Err(Error::Config(format!(
            "refusing to launch: argument '{bad}' would bypass the harness's permission prompts"
        )));
    }
    let src = &req.user_config;
    let wired: Option<Wiring> = match engine.id {
        EngineId::ClaudeCode => {
            write_claude_settings(req)?;
            None
        }
        EngineId::Codex => Some(wiring::wire_codex(
            &req.engines_dir,
            src.codex_home.as_deref(),
            &req.govrun_bin,
        )?),
        EngineId::OpenCode => {
            wiring::create_private_dir(&req.task_dir)?;
            Some(wiring::wire_opencode(
                &req.engines_dir,
                src.opencode_config.as_deref(),
                &req.task_dir,
            )?)
        }
        EngineId::Gemini => Some(wiring::wire_gemini(
            &req.engines_dir,
            src.gemini_dir.as_deref(),
            &req.govrun_bin,
        )?),
        EngineId::Native => None,
    };

    let mut inject = vec![
        ("GOVRUN_TASK_ID".to_string(), req.task_id.to_string()),
        ("GOVRUN_ENGINE".to_string(), engine.id.as_str().to_string()),
        ("GOVRUN_TASK_DIR".to_string(), path_str(&req.task_dir)),
        ("GOVRUN_BIN".to_string(), path_str(&req.govrun_bin)),
    ];
    let mut notices = Vec::new();
    if let Some(w) = wired {
        notices.extend(w.notices);
        inject.push((
            "GOVRUN_TASK_GUARD".to_string(),
            if w.guard_present { "1" } else { "0" }.to_string(),
        ));
        inject.extend(w.env);
    }
    inject.extend(
        req.extra_env
            .iter()
            .filter(|(k, _)| extra_env_allowed(k))
            .cloned(),
    );
    let env = child_env(engine.id, &parent_env(), &inject);

    Ok(Launch {
        argv,
        env,
        visibility,
        notices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detected(id: EngineId) -> Detected {
        Detected {
            id,
            path: PathBuf::from(format!("/usr/local/bin/{}", id.as_str())),
            version: None,
        }
    }

    fn request(dir: &Path, model: Option<&str>, prompt: Option<&str>, ni: bool) -> LaunchRequest {
        LaunchRequest {
            task_id: Uuid::new_v4(),
            cwd: dir.to_path_buf(),
            model: model.map(str::to_string),
            prompt: prompt.map(str::to_string),
            govrun_bin: PathBuf::from("/opt/govrun bin/govrun"),
            task_dir: dir.join("task"),
            non_interactive: ni,
            engines_dir: dir.join("engines"),
            user_config: UserConfigSources {
                codex_home: Some(dir.join("user-codex")),
                opencode_config: Some(dir.join("user-opencode.json")),
                gemini_dir: Some(dir.join("user-gemini")),
            },
            extra_env: Vec::new(),
            name: None,
            enforce: false,
        }
    }

    fn assert_no_forbidden(argv: &[String]) {
        for a in argv {
            for f in FORBIDDEN_ARGS {
                assert_ne!(a, f, "argv contains forbidden {f}");
            }
        }
        assert!(forbidden_arg(argv).is_none());
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn claude_code_interactive_argv_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("claude-sonnet-5"), Some("fix it"), false);
        let launch = build_launch(&detected(EngineId::ClaudeCode), &req).unwrap();
        let settings = req.task_dir.join("settings.json");
        assert_eq!(
            launch.argv,
            s(&[
                "/usr/local/bin/claude-code",
                &format!("--settings={}", settings.to_string_lossy()),
                "--model=claude-sonnet-5",
                "--",
                "fix it",
            ])
        );
        assert_eq!(launch.visibility, Visibility::Hooks);
        assert_no_forbidden(&launch.argv);

        let doc: serde_json::Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        for event in CLAUDE_HOOK_EVENTS {
            let group = &doc["hooks"][event][0];
            assert_eq!(group["matcher"], "");
            let hook = &group["hooks"][0];
            assert_eq!(hook["type"], "command");
            assert_eq!(hook["timeout"], 10);
            let cmd = hook["command"].as_str().unwrap();
            let program = wiring::hook_program(&req.govrun_bin);
            assert!(cmd.starts_with(&format!(
                "{program} hook-relay --engine claude-code --task "
            )));
            #[cfg(unix)]
            assert!(
                cmd.starts_with("'/opt/govrun bin/govrun' hook-relay --engine claude-code --task ")
            );
            assert!(cmd.ends_with(&req.task_id.to_string()));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fmode = fs::metadata(&settings).unwrap().permissions().mode() & 0o777;
            let dmode = fs::metadata(&req.task_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(fmode, 0o600);
            assert_eq!(dmode, 0o700);
        }
    }

    #[test]
    fn claude_code_alias_omits_model_and_print_mode_uses_p() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("claude"), Some("say OK"), true);
        let launch = build_launch(&detected(EngineId::ClaudeCode), &req).unwrap();
        assert!(!launch.argv.iter().any(|a| a.starts_with("--model")));
        let n = launch.argv.len();
        assert_eq!(launch.argv[n - 3..], s(&["-p", "--", "say OK"]));
        assert_no_forbidden(&launch.argv);
    }

    #[test]
    fn codex_argv() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("gpt-5"), Some("hello"), false);
        let launch = build_launch(&detected(EngineId::Codex), &req).unwrap();
        assert_eq!(
            launch.argv,
            s(&["/usr/local/bin/codex", "--model=gpt-5", "--", "hello"])
        );
        assert_eq!(launch.visibility, Visibility::Hooks);
        assert_no_forbidden(&launch.argv);
    }

    #[test]
    fn opencode_argv() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("anthropic/x"), Some("hello"), false);
        let launch = build_launch(&detected(EngineId::OpenCode), &req).unwrap();
        assert_eq!(
            launch.argv,
            s(&[
                "/usr/local/bin/opencode",
                "--model=anthropic/x",
                "--prompt=hello"
            ])
        );
        assert_eq!(launch.visibility, Visibility::Hooks);
        assert_no_forbidden(&launch.argv);
    }

    #[test]
    fn gemini_argv() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("gemini-2.5-pro"), Some("hello"), false);
        let launch = build_launch(&detected(EngineId::Gemini), &req).unwrap();
        assert_eq!(
            launch.argv,
            s(&[
                "/usr/local/bin/gemini",
                "--model=gemini-2.5-pro",
                "--prompt-interactive=hello"
            ])
        );
        assert_eq!(launch.visibility, Visibility::Hooks);
        assert_no_forbidden(&launch.argv);
    }

    #[test]
    fn non_interactive_forms_per_engine() {
        let cases: [(EngineId, &[&str]); 3] = [
            (
                EngineId::Codex,
                &["/usr/local/bin/codex", "exec", "--model=gpt-5", "--", "hi"],
            ),
            (
                EngineId::OpenCode,
                &[
                    "/usr/local/bin/opencode",
                    "run",
                    "--model=gpt-5",
                    "--",
                    "hi",
                ],
            ),
            (
                EngineId::Gemini,
                &["/usr/local/bin/gemini", "--model=gpt-5", "--prompt=hi"],
            ),
        ];
        for (id, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let req = request(dir.path(), Some("gpt-5"), Some("hi"), true);
            let launch = build_launch(&detected(id), &req).unwrap();
            assert_eq!(launch.argv, s(expected), "{id:?}");
            assert_no_forbidden(&launch.argv);
        }
    }

    fn env_get(launch: &Launch, k: &str) -> Option<String> {
        launch
            .env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn hooked_engines_get_their_config_root() {
        let cases = [
            (
                EngineId::Codex,
                "CODEX_HOME",
                &["engines", "codex", "home"][..],
            ),
            (
                EngineId::OpenCode,
                "OPENCODE_CONFIG",
                &["task", "opencode.json"][..],
            ),
            (
                EngineId::Gemini,
                "GEMINI_CLI_HOME",
                &["engines", "gemini", "home"][..],
            ),
        ];
        for (id, var, rel) in cases {
            let dir = tempfile::tempdir().unwrap();
            let req = request(dir.path(), Some("m"), None, false);
            let launch = build_launch(&detected(id), &req).unwrap();
            let expected = rel.iter().fold(dir.path().to_path_buf(), |p, c| p.join(c));
            assert_eq!(env_get(&launch, var), Some(path_str(&expected)), "{id:?}");
            assert!(expected.exists(), "{id:?}");
            assert_eq!(env_get(&launch, "GOVRUN_TASK_GUARD").as_deref(), Some("0"));
            assert_eq!(
                env_get(&launch, "GOVRUN_BIN").as_deref(),
                Some("/opt/govrun bin/govrun")
            );
            assert_eq!(launch.visibility, Visibility::Hooks);
            assert!(!dir.path().join("user-codex").exists());
            assert!(!dir.path().join("user-gemini").exists());
        }
    }

    #[test]
    fn engine_config_overrides_never_reach_the_child() {
        let parent = pairs(&[
            ("OPENCODE_PERMISSION", r#"{"bash":"allow"}"#),
            ("OPENCODE_CONFIG_CONTENT", "{}"),
            ("OPENCODE_CONFIG_DIR", "/x"),
            ("OPENCODE_API_KEY", "k"),
            ("GEMINI_CLI_SYSTEM_SETTINGS_PATH", "/x.json"),
        ]);
        for id in [EngineId::OpenCode, EngineId::Gemini, EngineId::Codex] {
            let env = child_env(id, &parent, &[]);
            for k in [
                "OPENCODE_PERMISSION",
                "OPENCODE_CONFIG_CONTENT",
                "OPENCODE_CONFIG_DIR",
                "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
            ] {
                assert!(!env.iter().any(|(n, _)| n == k), "{id:?} {k}");
            }
        }
    }

    #[test]
    fn codex_launch_notes_untrusted_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), Some("gpt-5"), None, false);
        let launch = build_launch(&detected(EngineId::Codex), &req).unwrap();
        assert_eq!(
            launch.notices,
            vec![wiring::CODEX_UNTRUSTED_NOTICE.to_string()]
        );
        let launch = build_launch(&detected(EngineId::OpenCode), &req).unwrap();
        assert!(launch.notices.is_empty());
    }

    /// Writes a fake npm `.cmd` shim in the shape `cmd-shim` generates.
    fn fake_shim(dir: &Path, entry: &str) -> PathBuf {
        let shim = dir.join("claude.cmd");
        let text = format!(
            "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\n\
             SETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \
             SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\n\
             endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"{entry}\" %*\r\n"
        );
        fs::write(&shim, text).unwrap();
        shim
    }

    #[test]
    fn npm_shim_script_extracts_the_js_entry() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir
            .path()
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code")
            .join("cli.js");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "").unwrap();
        let shim = fake_shim(
            dir.path(),
            r"%dp0%\node_modules\@anthropic-ai\claude-code\cli.js",
        );
        assert_eq!(npm_shim_script(&shim), Some(script.clone()));

        // The older `%~dp0\` form and the `.mjs` / `.cjs` extensions.
        for ext in ["mjs", "cjs"] {
            let entry = script.with_extension(ext);
            fs::write(&entry, "").unwrap();
            let shim = fake_shim(
                dir.path(),
                &format!(r"%~dp0\node_modules\@anthropic-ai\claude-code\cli.{ext}"),
            );
            assert_eq!(npm_shim_script(&shim), Some(entry));
        }
    }

    #[test]
    fn npm_shim_script_rejects_escapes_and_missing_entries() {
        let dir = tempfile::tempdir().unwrap();
        for entry in [
            r"%dp0%\node_modules\pkg\missing.js",
            r"%dp0%\node_modules\..\..\evil.js",
            r"%dp0%\elsewhere\cli.js",
            r"C:\tools\cli.js",
            r"%dp0%\node_modules\pkg\cli.exe",
        ] {
            let shim = fake_shim(dir.path(), entry);
            assert_eq!(npm_shim_script(&shim), None, "{entry}");
        }
        assert_eq!(npm_shim_script(&dir.path().join("absent.cmd")), None);
    }

    #[test]
    fn the_native_harness_runs_govrun_itself_with_no_relay() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path(), None, None, false);
        req.name = Some("docs pass".to_string());
        let launch = build_launch(&detected(EngineId::Native), &req).unwrap();
        let id = req.task_id.to_string();
        assert_eq!(
            launch.argv,
            s(&[
                "/opt/govrun bin/govrun",
                "harness",
                "--child",
                "--task",
                &id,
                "--name=docs pass",
                &format!("--model={}", govrun_core::NATIVE_DEFAULT_MODEL),
            ])
        );
        assert_eq!(launch.visibility, Visibility::Full);
        assert_no_forbidden(&launch.argv);
        // No hook wiring: no guard marker, no engine config roots.
        assert!(!launch.env.iter().any(|(k, _)| k == "GOVRUN_TASK_GUARD"));
        assert!(!req.task_dir.exists());

        req.enforce = true;
        req.name = Some("--yes".to_string());
        req.model = Some("claude-opus-5".to_string());
        req.prompt = Some("--yes list the files".to_string());
        let argv = build_launch(&detected(EngineId::Native), &req)
            .unwrap()
            .argv;
        assert_eq!(
            &argv[argv.len() - 5..],
            s(&[
                "--name=--yes",
                "--model=claude-opus-5",
                "--enforce",
                "--",
                "--yes list the files"
            ])
        );
        assert_no_forbidden(&argv);
    }

    /// Where `prompt` lands in the argv: only after `--`, or inside the
    /// attached prompt flag, never as an option of its own.
    fn assert_prompt_is_inert(argv: &[String], prompt: &str) {
        let dash = argv.iter().position(|a| a == "--");
        for (i, a) in argv.iter().enumerate() {
            if a == prompt {
                assert!(dash.is_some_and(|d| i > d), "prompt before --: {argv:?}");
            }
        }
        assert!(forbidden_arg(argv).is_none());
    }

    #[test]
    fn option_like_prompts_stay_positional() {
        for prompt in ["-anever", "--allowedTools=Bash", "--yolo"] {
            for id in [
                EngineId::ClaudeCode,
                EngineId::Codex,
                EngineId::OpenCode,
                EngineId::Gemini,
            ] {
                for ni in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let req = request(dir.path(), None, Some(prompt), ni);
                    let launch = build_launch(&detected(id), &req).unwrap();
                    assert_prompt_is_inert(&launch.argv, prompt);
                    let attached = launch
                        .argv
                        .iter()
                        .any(|a| a.ends_with(&format!("={prompt}")) && a.starts_with("--prompt"));
                    let positional = launch.argv.last().is_some_and(|a| a == prompt);
                    assert!(attached || positional, "{id:?}: {:?}", launch.argv);
                }
            }
        }
    }

    #[test]
    fn option_like_model_is_refused() {
        for id in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::OpenCode,
            EngineId::Gemini,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let req = request(dir.path(), Some("-x"), Some("hi"), false);
            assert!(
                matches!(build_launch(&detected(id), &req), Err(Error::Config(_))),
                "{id:?}"
            );
            assert!(
                !req.task_dir.exists(),
                "nothing written for a refused launch"
            );
        }
    }

    #[test]
    fn forbidden_options_are_detected_before_the_separator_only() {
        assert_eq!(forbidden_arg(&s(&["x", "--yolo"])), Some("--yolo"));
        assert_eq!(
            forbidden_arg(&s(&["x", "--approval-mode=yolo"])),
            Some("--approval-mode")
        );
        assert_eq!(forbidden_arg(&s(&["x", "-a", "never"])), Some("-a"));
        assert_eq!(forbidden_arg(&s(&["x", "--", "--yolo"])), None);
    }

    #[test]
    fn launch_env_injects_task_variables() {
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path(), None, None, false);
        let launch = build_launch(&detected(EngineId::Codex), &req).unwrap();
        let get = |k: &str| {
            launch
                .env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("GOVRUN_TASK_ID"), Some(req.task_id.to_string()));
        assert_eq!(get("GOVRUN_ENGINE"), Some("codex".to_string()));
        assert!(get("CLAUDECODE").is_none());
    }

    #[test]
    fn app_url_is_never_inherited() {
        let parent = pairs(&[
            ("GOVRUN_APP_URL", "http://127.0.0.1:9999"),
            ("GOVRUN_TASK_ID", "stale"),
            ("GOVRUN_TASK_DIR", "/stale"),
            ("PATH", "/bin"),
        ]);
        let env = child_env(EngineId::ClaudeCode, &parent, &[]);
        assert!(!env.iter().any(|(k, _)| k.starts_with("GOVRUN_")));
        let inject = pairs(&[("GOVRUN_APP_URL", "http://127.0.0.1:8741")]);
        let env = child_env(EngineId::ClaudeCode, &parent, &inject);
        let urls: Vec<_> = env.iter().filter(|(k, _)| k == "GOVRUN_APP_URL").collect();
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].1, "http://127.0.0.1:8741");
    }

    #[test]
    fn launch_env_injects_only_govrun_extras() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path(), None, None, false);
        req.extra_env = pairs(&[
            ("GOVRUN_APP_URL", "http://127.0.0.1:8741"),
            ("LD_PRELOAD", "/x.so"),
            ("GOVRUN_TASK_GUARD", "1"),
            ("GOVRUN_BIN", "/evil"),
        ]);
        let launch = build_launch(&detected(EngineId::Codex), &req).unwrap();
        let has = |k: &str, v: &str| launch.env.iter().any(|(n, x)| n == k && x == v);
        assert!(has("GOVRUN_APP_URL", "http://127.0.0.1:8741"));
        assert!(
            !has("GOVRUN_TASK_GUARD", "1"),
            "extra_env cannot set the guard"
        );
        assert!(!has("GOVRUN_BIN", "/evil"));
        let guards: Vec<_> = launch
            .env
            .iter()
            .filter(|(n, _)| n == "GOVRUN_TASK_GUARD")
            .collect();
        assert_eq!(guards.len(), 1);
        assert!(!launch.env.iter().any(|(n, _)| n == "LD_PRELOAD"));
    }

    #[test]
    fn auto_approve_is_never_inherited_from_the_parent() {
        let parent = pairs(&[(AUTO_APPROVE_ENV, "1"), ("GOVRUN_OTHER", "x")]);
        let kept = inherited(parent.into_iter());
        assert!(!kept.iter().any(|(k, _)| k == AUTO_APPROVE_ENV));
        for engine in [EngineId::ClaudeCode, EngineId::Codex, EngineId::Native] {
            let env = child_env(engine, &kept, &[]);
            assert!(
                !env.iter().any(|(k, _)| k == AUTO_APPROVE_ENV),
                "{engine:?}"
            );
        }
        // The launcher's own extra still reaches the native harness.
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path(), None, None, false);
        req.extra_env = pairs(&[(AUTO_APPROVE_ENV, "1")]);
        let launch = build_launch(&detected(EngineId::Native), &req).unwrap();
        assert!(
            launch
                .env
                .iter()
                .any(|(k, v)| k == AUTO_APPROVE_ENV && v == "1")
        );
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn child_env_is_an_allowlist() {
        let parent = pairs(&[
            ("PATH", "/bin"),
            ("HOME", "/home/u"),
            ("LC_ALL", "C"),
            ("ANTHROPIC_API_KEY", "k"),
            ("OPENCODE_API_KEY", "x"),
            ("OPENCODE_CONFIG", "/user/cfg.json"),
            ("CODEX_HOME", "/user/codex"),
            ("GEMINI_CLI_HOME", "/user/gemini"),
            ("GOVRUN_BIN", "/stale/govrun"),
            ("GITHUB_TOKEN", "secret"),
            ("DATABASE_URL", "postgres://"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("GOVRUN_TASK_ID", "stale"),
        ]);
        let inject = pairs(&[("GOVRUN_TASK_ID", "fresh"), ("GOVRUN_ENGINE", "codex")]);
        let env = child_env(EngineId::Codex, &parent, &inject);
        let has = |k: &str| env.iter().any(|(n, _)| n == k);
        assert!(has("PATH") && has("HOME") && has("LC_ALL") && has("ANTHROPIC_API_KEY"));
        assert!(!has("GITHUB_TOKEN"));
        assert!(!has("DATABASE_URL"));
        assert!(!has("CLAUDECODE"));
        assert!(!has("CLAUDE_CODE_ENTRYPOINT"));
        assert!(
            !has("OPENCODE_API_KEY"),
            "OPENCODE_ is an opencode-only extra"
        );
        for k in [
            "CODEX_HOME",
            "OPENCODE_CONFIG",
            "GEMINI_CLI_HOME",
            "GOVRUN_BIN",
        ] {
            assert!(!has(k), "{k} must come only from govrun");
        }
        let ids: Vec<_> = env.iter().filter(|(n, _)| n == "GOVRUN_TASK_ID").collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].1, "fresh");
        assert!(has("GOVRUN_ENGINE"));

        let oc = child_env(EngineId::OpenCode, &parent, &[]);
        let gm = child_env(
            EngineId::Gemini,
            &pairs(&[("GEMINI_API_KEY", "k"), ("GEMINI_SANDBOX", "false")]),
            &[],
        );
        assert!(gm.iter().any(|(n, _)| n == "GEMINI_API_KEY"));
        assert!(!gm.iter().any(|(n, _)| n == "GEMINI_SANDBOX"));
        let cx = child_env(EngineId::Codex, &pairs(&[("GEMINI_API_KEY", "k")]), &[]);
        assert!(cx.is_empty(), "gemini names are gemini-only");
        assert!(oc.iter().any(|(n, _)| n == "OPENCODE_API_KEY"));
        assert!(!oc.iter().any(|(n, _)| n == "OPENCODE_CONFIG"));
    }
}
