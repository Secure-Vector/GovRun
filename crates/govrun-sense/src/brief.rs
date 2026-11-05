//! `.govrun/brief.md`: the project's goal, rules, commands, no-go paths and
//! structure rules, in a small markdown convention (see the crate README).
//! When there is no brief, [`Brief::detect`] finds the usual commands from
//! the project files.

use std::path::{Path, PathBuf};

use globset::Glob;
use serde_json::Value;

/// Where the brief lives, relative to the workspace.
pub const BRIEF_PATH: &str = ".govrun/brief.md";

/// Default sensor timeout in seconds.
pub const DEFAULT_SENSOR_TIMEOUT: u64 = 120;

/// Default total sensor time per tool result, in seconds (`[sensors]
/// budget_secs` in `.govrun/policy.toml`).
pub const DEFAULT_SENSOR_BUDGET: u64 = 60;

/// Default repository map budget in tokens.
pub const DEFAULT_MAP_TOKENS: u32 = 3_000;

/// The command a sensor runs. `{crate}` and `{file}` are resolved from the
/// edited path when the sensor runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commands {
    pub fmt: Option<String>,
    pub lint: Option<String>,
    pub typecheck: Option<String>,
    pub test: Option<String>,
}

impl Commands {
    pub fn is_empty(&self) -> bool {
        self.fmt.is_none() && self.lint.is_none() && self.typecheck.is_none() && self.test.is_none()
    }
}

/// One structure rule, checked in process after every edit.
#[derive(Debug, Clone)]
pub enum StructureRule {
    /// `max-file-lines: 800`
    MaxFileLines(usize),
    /// `no-import: crate_a -> crate_b`: code in `from` may not import `to`.
    NoImport { from: String, to: String },
    /// `boundary: crates/x/** may not use reqwest`
    Boundary { glob: Glob, name: String },
}

/// `## Options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// `check-first: true` (used by the session owner).
    pub check_first: bool,
    /// `sensor-timeout: 120` (seconds).
    pub sensor_timeout: Option<u64>,
    /// `map-tokens: 3000`
    pub map_tokens: Option<u32>,
    /// `gc-on-exit: true`: collect drift when the session ends.
    pub gc_on_exit: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Brief {
    pub goal: String,
    pub rules: Vec<String>,
    pub commands: Commands,
    pub never_touch: Vec<Glob>,
    pub structure: Vec<StructureRule>,
    pub options: Options,
    /// Whether the brief's `## Commands` section configured at least one
    /// command. When it did, its commands are the whole list; when not
    /// (no section, or only empty placeholders), detected commands apply.
    pub has_commands: bool,
    /// Section names this parser does not know (a warning in `doctor`).
    pub unknown_sections: Vec<String>,
    /// Commands that were dropped (bad quoting, shell operators, unknown
    /// names); the rest of the brief still applies.
    pub warnings: Vec<BriefError>,
}

/// A line of the brief this parser could not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{BRIEF_PATH} line {line}: {reason}: `{text}`")]
pub struct BriefError {
    pub line: usize,
    pub text: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Goal,
    Rules,
    Commands,
    NeverTouch,
    Structure,
    Options,
    Unknown,
}

fn section(name: &str) -> Section {
    let name = name.trim().to_ascii_lowercase();
    // `## Learned (govrun /learn, <date>)`: rules the harness learned.
    if name.starts_with("learned") {
        return Section::Rules;
    }
    match name.as_str() {
        "goal" => Section::Goal,
        "rules" => Section::Rules,
        "commands" => Section::Commands,
        "never touch" => Section::NeverTouch,
        "structure" => Section::Structure,
        "options" => Section::Options,
        _ => Section::Unknown,
    }
}

/// A list item without its bullet and surrounding backticks.
pub(crate) fn item(line: &str) -> &str {
    let l = line.trim();
    let l = l
        .strip_prefix("- ")
        .or_else(|| l.strip_prefix("* "))
        .unwrap_or(l)
        .trim();
    l.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(l)
        .trim()
}

fn key_value(line: &str) -> Option<(String, String)> {
    let (k, v) = line.split_once(':')?;
    let k = k.trim().to_ascii_lowercase();
    if k.is_empty() || k.contains(' ') {
        return None;
    }
    Some((k, v.trim().to_string()))
}

impl Brief {
    /// Reads `.govrun/brief.md`; `Ok(None)` when there is none, when it is
    /// reached through a link, or when it is over [`crate::BRIEF_MAX_BYTES`]
    /// (`govrun doctor` says why).
    pub fn load(workspace: &Path) -> Result<Option<Brief>, BriefError> {
        match crate::checks::read_brief(workspace) {
            Ok(Some(text)) => Brief::parse(&text).map(Some),
            _ => Ok(None),
        }
    }

    /// The brief when there is one, with detected commands when it has no
    /// `## Commands` section; else detected commands only.
    pub fn load_or_detect(workspace: &Path) -> Result<Brief, BriefError> {
        let mut brief = Brief::load(workspace)?.unwrap_or_default();
        if !brief.has_commands {
            brief.commands = Brief::detect(workspace);
        }
        Ok(brief)
    }

    pub fn parse(text: &str) -> Result<Brief, BriefError> {
        let mut b = Brief::default();
        let mut sec = Section::None;
        let mut goal: Vec<&str> = Vec::new();
        let mut fenced = false;
        // `<!-- ... -->` comments (the init templates explain each section
        // with them) are skipped, on one line or across several.
        let mut in_comment = false;
        let mut comment_opened = 0usize;
        for (i, raw) in text.lines().enumerate() {
            let n = i + 1;
            let err = |reason: &str| BriefError {
                line: n,
                text: raw.trim().to_string(),
                reason: reason.to_string(),
            };
            let mut line = raw.trim();
            // A comment that closes on its line leaves the rest of the line
            // to parse; one that does not close runs to its `-->`.
            if !fenced && in_comment {
                match line.find("-->") {
                    Some(i) => {
                        in_comment = false;
                        line = line[i + 3..].trim();
                    }
                    None => continue,
                }
            } else if !fenced && let Some(rest) = line.strip_prefix("<!--") {
                match rest.find("-->") {
                    Some(i) => line = rest[i + 3..].trim(),
                    None => {
                        in_comment = true;
                        comment_opened = n;
                        continue;
                    }
                }
            }
            if line.is_empty() {
                continue;
            }
            if line.starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if !fenced && let Some(h) = line.strip_prefix("## ") {
                sec = section(h);
                if sec == Section::Unknown {
                    b.unknown_sections.push(h.trim().to_string());
                }
                continue;
            }
            if !fenced && line.starts_with('#') && !line.starts_with("##") {
                continue;
            }
            if line.is_empty() {
                continue;
            }
            match sec {
                Section::None | Section::Unknown => {}
                Section::Goal => goal.push(line),
                Section::Rules => {
                    if let Some(r) = line.strip_prefix("- ") {
                        b.rules.push(r.trim().to_string());
                    }
                }
                // A bad command is dropped with a warning; the rest of the
                // brief (goal, rules, never touch) still applies.
                Section::Commands => {
                    let Some((k, v)) = key_value(item(line)) else {
                        b.warnings.push(err("expected `name: command`"));
                        continue;
                    };
                    // `test: cargo test # the fast set`: an unquoted `#`
                    // starting a word opens a comment, as in a shell.
                    let v = strip_comment(&v).to_string();
                    // `- Test:` with nothing after it is a placeholder (the
                    // init template ships them): not configured, no warning.
                    if v.is_empty() {
                        continue;
                    }
                    if let Err(r) = split(&v) {
                        b.warnings.push(err(&r));
                        continue;
                    }
                    let slot = match k.as_str() {
                        "fmt" | "format" => &mut b.commands.fmt,
                        "lint" => &mut b.commands.lint,
                        "typecheck" | "check" => &mut b.commands.typecheck,
                        "test" => &mut b.commands.test,
                        _ => {
                            b.warnings
                                .push(err("unknown command name (fmt, lint, typecheck, test)"));
                            continue;
                        }
                    };
                    *slot = Some(v);
                    b.has_commands = true;
                }
                Section::NeverTouch => {
                    let g = Glob::new(item(line)).map_err(|e| err(&format!("bad glob ({e})")))?;
                    b.never_touch.push(g);
                }
                Section::Structure => b
                    .structure
                    .push(structure_rule(item(line)).map_err(|r| err(&r))?),
                Section::Options => {
                    let (k, v) =
                        key_value(item(line)).ok_or_else(|| err("expected `name: value`"))?;
                    match k.as_str() {
                        "check-first" => {
                            b.options.check_first = v
                                .parse::<bool>()
                                .map_err(|_| err("expected true or false"))?;
                        }
                        "sensor-timeout" => {
                            b.options.sensor_timeout =
                                Some(v.parse().map_err(|_| err("expected seconds"))?);
                        }
                        "gc-on-exit" => {
                            b.options.gc_on_exit = v
                                .parse::<bool>()
                                .map_err(|_| err("expected true or false"))?;
                        }
                        "map-tokens" => {
                            b.options.map_tokens =
                                Some(v.parse().map_err(|_| err("expected a token count"))?);
                        }
                        _ => return Err(err("unknown option")),
                    }
                }
            }
        }
        if in_comment {
            return Err(BriefError {
                line: comment_opened,
                text: "<!--".to_string(),
                reason: "comment never closed with -->; the lines after it would be ignored"
                    .to_string(),
            });
        }
        b.goal = goal.join("\n");
        Ok(b)
    }

    /// The usual commands for the project files at the workspace root.
    pub fn detect(workspace: &Path) -> Commands {
        let has = |f: &str| workspace.join(f).is_file();
        if has("Cargo.toml") {
            return Commands {
                // Check-only: a sensor never rewrites the model's files.
                fmt: Some("cargo fmt --all --check".into()),
                lint: Some("cargo clippy --workspace -- -D warnings".into()),
                typecheck: Some("cargo check --workspace".into()),
                test: Some("cargo test -p {crate}".into()),
            };
        }
        if has("package.json") {
            let pkg: Value = std::fs::read_to_string(workspace.join("package.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            let script = |name: &str| {
                pkg.get("scripts")
                    .and_then(|s| s.get(name))
                    .and_then(Value::as_str)
            };
            let jest = script("test").is_some_and(|s| s.contains("jest"));
            return Commands {
                // `format` rewrites files; only a check script is run.
                fmt: script("format:check").map(|_| "npm run format:check".to_string()),
                lint: script("lint").map(|_| "npm run lint".to_string()),
                typecheck: script("typecheck").map(|_| "npm run typecheck".to_string()),
                test: script("test").map(|_| {
                    if jest {
                        "npx jest --findRelatedTests {file}".to_string()
                    } else {
                        "npm test".to_string()
                    }
                }),
            };
        }
        if has("pyproject.toml") {
            return Commands {
                fmt: Some("ruff format --check".into()),
                lint: Some("ruff check --output-format concise".into()),
                typecheck: Some("mypy .".into()),
                test: Some("pytest -q".into()),
            };
        }
        if has("go.mod") {
            return Commands {
                fmt: Some("gofmt -l .".into()),
                lint: Some("go vet ./...".into()),
                typecheck: None,
                test: Some("go test ./...".into()),
            };
        }
        Commands::default()
    }
}

fn structure_rule(line: &str) -> Result<StructureRule, String> {
    let (k, v) = line
        .split_once(':')
        .ok_or_else(|| "expected `rule: value`".to_string())?;
    let v = v.trim();
    match k.trim() {
        "max-file-lines" => v
            .parse()
            .map(StructureRule::MaxFileLines)
            .map_err(|_| "expected a line count".to_string()),
        "no-import" => {
            let (a, b) = v
                .split_once("->")
                .ok_or_else(|| "expected `crate_a -> crate_b`".to_string())?;
            let (a, b) = (a.trim(), b.trim());
            if a.is_empty() || b.is_empty() {
                return Err("expected `crate_a -> crate_b`".to_string());
            }
            Ok(StructureRule::NoImport {
                from: a.to_string(),
                to: b.to_string(),
            })
        }
        "boundary" => {
            let (g, name) = v
                .split_once(" may not use ")
                .ok_or_else(|| "expected `<glob> may not use <name>`".to_string())?;
            let glob = Glob::new(g.trim()).map_err(|e| format!("bad glob ({e})"))?;
            let name = name.trim();
            if name.is_empty() {
                return Err("expected `<glob> may not use <name>`".to_string());
            }
            Ok(StructureRule::Boundary {
                glob,
                name: name.to_string(),
            })
        }
        _ => Err("unknown structure rule (max-file-lines, no-import, boundary)".to_string()),
    }
}

/// The workspace-relative path with `/` separators.
pub fn rel(workspace: &Path, file: &Path) -> String {
    let p: PathBuf = match file.strip_prefix(workspace) {
        Ok(r) => r.to_path_buf(),
        // One side went through a symlink or a `\\?\` prefix: compare the
        // canonical forms.
        Err(_) if file.is_absolute() => {
            let f = canonical(file);
            match f.strip_prefix(canonical(workspace)) {
                Ok(r) => r.to_path_buf(),
                Err(_) => file.to_path_buf(),
            }
        }
        Err(_) => file.to_path_buf(),
    };
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The canonical form of `path` without a Windows `\\?\` prefix. A path
/// that does not exist yet keeps its missing tail under the canonical form
/// of its nearest existing ancestor.
pub fn canonical(path: &Path) -> PathBuf {
    if let Ok(c) = dunce::canonicalize(path) {
        return c;
    }
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name);
        }
        if let Ok(mut c) = dunce::canonicalize(parent) {
            for n in tail.iter().rev() {
                c.push(n);
            }
            return c;
        }
        cur = parent;
    }
    path.to_path_buf()
}

/// The Cargo package that owns `file`: the nearest Cargo.toml with a
/// `[package]` name, walking up to the workspace root.
pub fn crate_of(workspace: &Path, file: &Path) -> Option<String> {
    let workspace = &canonical(workspace);
    let abs = canonical(&if file.is_absolute() {
        file.to_path_buf()
    } else {
        workspace.join(file)
    });
    let mut dir: Option<&Path> = abs.parent();
    while let Some(d) = dir {
        if let Ok(text) = std::fs::read_to_string(d.join("Cargo.toml"))
            && let Some(name) = package_name(&text)
        {
            return Some(name);
        }
        if d == workspace || !d.starts_with(workspace) {
            break;
        }
        dir = d.parent();
    }
    None
}

fn package_name(cargo_toml: &str) -> Option<String> {
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_package = l == "[package]";
            continue;
        }
        if in_package
            && let Some(v) = l.strip_prefix("name")
            && let Some(v) = v.trim_start().strip_prefix('=')
        {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Rust files: what a `cargo`/`rustfmt` command checks.
pub const OWNS_CARGO: &[&str] = &[".rs", "Cargo.toml", "Cargo.lock"];
/// Python files: `ruff`, `mypy`, `pytest`, `python`.
pub const OWNS_PYTHON: &[&str] = &[".py", ".pyi", "pyproject.toml"];
/// Go files: `go`, `gofmt`.
pub const OWNS_GO: &[&str] = &[".go", "go.mod", "go.sum"];
/// Node files: `npm`, `npx`, `node` and the usual JS tools.
pub const OWNS_NODE: &[&str] = &[
    ".js",
    ".jsx",
    ".ts",
    ".tsx",
    ".mjs",
    ".cjs",
    ".mts",
    ".cts",
    ".vue",
    ".svelte",
    "package.json",
    "tsconfig.json",
];

/// The files a sensor command's toolchain owns, by its program (`cargo`
/// owns `.rs` and `Cargo.toml`); `None` for a program govrun does not
/// know, which then runs for every edit. An entry starting with `.` is an
/// extension, any other a file name.
pub fn owns(command: &str) -> Option<&'static [&'static str]> {
    let words = split(strip_comment(command)).ok()?;
    let mut i = 0;
    // `npx tool`, `python -m tool`, `uv run tool`: the tool decides.
    let program = loop {
        let w = words.get(i)?;
        let name = Path::new(w)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(w)
            .to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name).to_string();
        match name.as_str() {
            "uv" | "poetry" | "pipenv" if words.get(i + 1).is_some_and(|w| w == "run") => i += 2,
            _ => break name,
        }
    };
    Some(match program.as_str() {
        "cargo" | "rustfmt" | "cargo-clippy" | "clippy-driver" => OWNS_CARGO,
        "ruff" | "mypy" | "pytest" | "black" | "flake8" | "pyright" | "pylint" | "isort"
        | "python" | "python3" => OWNS_PYTHON,
        "go" | "gofmt" | "golangci-lint" => OWNS_GO,
        "npm" | "npx" | "yarn" | "pnpm" | "node" | "bun" | "tsc" | "eslint" | "prettier"
        | "jest" | "vitest" | "biome" => OWNS_NODE,
        _ => return None,
    })
}

/// Whether `file` is one of `owned` (see [`owns`]).
pub fn is_owned(owned: &[&str], file: &Path) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    owned.iter().any(|o| {
        if o.starts_with('.') {
            name.len() > o.len() && name.ends_with(o)
        } else {
            name == *o
        }
    })
}

/// A string list under `[workspace]` in a root `Cargo.toml` (`members`,
/// `exclude`), possibly over several lines. `None` without `[workspace]`.
fn workspace_list(text: &str, key: &str) -> Option<Vec<String>> {
    let mut in_ws = false;
    let mut found_ws = false;
    let mut list = String::new();
    let mut collecting = false;
    for line in text.lines() {
        let l = line.split('#').next().unwrap_or("").trim();
        if collecting {
            list.push_str(l);
            if l.contains(']') {
                collecting = false;
            }
            continue;
        }
        if l.starts_with('[') && !l.starts_with("[[") && !l.contains('=') {
            in_ws = l == "[workspace]";
            found_ws |= in_ws;
            continue;
        }
        if in_ws
            && list.is_empty()
            && let Some(v) = l.strip_prefix(key)
            && let Some(v) = v.trim_start().strip_prefix('=')
        {
            list.push_str(v.trim());
            collecting = !v.contains(']');
        }
    }
    found_ws.then(|| {
        list.trim()
            .trim_start_matches('[')
            .split([',', ']'])
            .map(|e| e.trim().trim_matches('"').trim_matches('\'').to_string())
            .filter(|e| !e.is_empty())
            .collect()
    })
}

/// The folders a `members`/`exclude` entry names: a glob in the last path
/// part is expanded to the folders holding a `Cargo.toml`.
fn member_dirs(workspace: &Path, entry: &str) -> Vec<PathBuf> {
    let rel = Path::new(entry);
    if !entry.contains(['*', '?', '[']) {
        return vec![canonical(&workspace.join(rel))];
    }
    let last = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let parent = workspace.join(rel.parent().unwrap_or(Path::new("")));
    let Ok(glob) = Glob::new(last) else {
        return Vec::new();
    };
    let m = glob.compile_matcher();
    let Ok(dir) = std::fs::read_dir(&parent) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = dir
        .flatten()
        .filter(|e| m.is_match(e.file_name()) && e.path().join("Cargo.toml").is_file())
        .map(|e| canonical(&e.path()))
        .collect();
    out.sort();
    out
}

/// The member folders of the Cargo workspace at `workspace` (canonical):
/// the root `Cargo.toml`'s `[workspace] members` without its `exclude`,
/// plus the root itself when it also has a `[package]`. Without a
/// `[workspace]` table, the root when it has a `[package]`.
pub fn workspace_members(workspace: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(workspace.join("Cargo.toml")) else {
        return Vec::new();
    };
    let root = canonical(workspace);
    let mut out = Vec::new();
    if package_name(&text).is_some() {
        out.push(root.clone());
    }
    let Some(members) = workspace_list(&text, "members") else {
        return out;
    };
    let excluded: Vec<PathBuf> = workspace_list(&text, "exclude")
        .unwrap_or_default()
        .iter()
        .flat_map(|e| member_dirs(workspace, e))
        .collect();
    for dir in members.iter().flat_map(|e| member_dirs(workspace, e)) {
        if !excluded.contains(&dir) && !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// The package owning `file` when its manifest folder is one of
/// `members`: the nearest `Cargo.toml` with a `[package]`.
fn member_crate_of(workspace: &Path, members: &[PathBuf], file: &Path) -> Option<String> {
    let ws = canonical(workspace);
    let abs = canonical(&if file.is_absolute() {
        file.to_path_buf()
    } else {
        ws.join(file)
    });
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if !d.starts_with(&ws) {
            return None;
        }
        if let Ok(text) = std::fs::read_to_string(d.join("Cargo.toml"))
            && let Some(name) = package_name(&text)
        {
            return members.iter().any(|m| m == d).then_some(name);
        }
        dir = d.parent();
    }
    None
}

/// The `-p` packages for a workspace-wide cargo command run after edits
/// to `files`: the member crate owning each file, deduplicated in
/// first-seen order. `None` (keep `--workspace`) when the workspace has
/// fewer than two members, when a file is the root `Cargo.toml` or
/// `Cargo.lock`, or when a file belongs to no member (an excluded crate,
/// a fixture under `tests/`).
pub fn scope_packages(workspace: &Path, files: &[PathBuf]) -> Option<Vec<String>> {
    let members = workspace_members(workspace);
    if members.len() < 2 {
        return None;
    }
    let root = canonical(workspace);
    let mut out: Vec<String> = Vec::new();
    for f in files {
        let abs = if f.is_absolute() {
            f.clone()
        } else {
            root.join(f)
        };
        let name = abs.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let at_root = abs.parent().is_some_and(|p| canonical(p) == root);
        if at_root && matches!(name, "Cargo.toml" | "Cargo.lock") {
            return None;
        }
        let krate = member_crate_of(workspace, &members, f).filter(|k| valid_crate(k))?;
        if !out.contains(&krate) {
            out.push(krate);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `command` without a trailing comment: everything from the first `#`
/// that starts a word outside single or double quotes (and is not escaped
/// with a backslash) is dropped, as a shell would. A `#` inside quotes or
/// inside a word (`a#b`) stays.
pub fn strip_comment(command: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut word_start = true;
    for (i, c) in command.char_indices() {
        if escaped {
            escaped = false;
            word_start = false;
            continue;
        }
        match (quote, c) {
            (None | Some('"'), '\\') => escaped = true,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '#') if word_start => return command[..i].trim_end(),
            _ => {}
        }
        word_start = quote.is_none() && !escaped && c.is_whitespace();
    }
    command.trim_end()
}

/// Splits a command into argv, shell-words style: single quotes are
/// literal, double quotes allow `\"` and `\\`, a backslash escapes the next
/// character outside quotes. Commands run without a shell, so shell
/// operators (`|`, `&&`, `;`, redirections) are refused: point the command
/// at a script instead.
pub fn split(command: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = command.chars().peekable();
    let push = |cur: &mut String, started: &mut bool, quoted: &mut bool, out: &mut Vec<String>| {
        if *started {
            let w = std::mem::take(cur);
            if !*quoted
                && matches!(
                    w.as_str(),
                    "|" | "||" | "&&" | "&" | ";" | ">" | ">>" | "<" | "2>" | "2>&1"
                )
            {
                return Err(format!(
                    "`{w}` is a shell operator and commands run without a shell; \
                     write `sh -c \"cargo test && npm test\"` or point the command at a script"
                ));
            }
            out.push(w);
        }
        *started = false;
        *quoted = false;
        Ok(())
    };
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => push(&mut cur, &mut started, &mut quoted, &mut out)?,
            '\'' => {
                started = true;
                quoted = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return Err("unterminated single quote".to_string()),
                    }
                }
            }
            '"' => {
                started = true;
                quoted = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(x @ ('"' | '\\' | '$' | '`')) => cur.push(x),
                            Some(x) => {
                                cur.push('\\');
                                cur.push(x);
                            }
                            None => return Err("unterminated double quote".to_string()),
                        },
                        Some(x) => cur.push(x),
                        None => return Err("unterminated double quote".to_string()),
                    }
                }
            }
            '\\' => {
                started = true;
                match chars.next() {
                    Some(x) => cur.push(x),
                    None => cur.push('\\'),
                }
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    push(&mut cur, &mut started, &mut quoted, &mut out)?;
    if out.is_empty() {
        return Err("empty command".to_string());
    }
    Ok(out)
}

/// Whether `name` is a crate name that may go on a command line.
pub fn valid_crate(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// argv for display: elements with spaces or quotes are single-quoted.
pub fn display(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.is_empty()
                || a.chars()
                    .any(|c| c.is_whitespace() || c == '\'' || c == '"')
            {
                format!("'{}'", a.replace('\'', "'\\''"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A workspace-relative path that cannot be read as an option.
fn safe_path(workspace: &Path, file: &Path) -> String {
    let r = rel(workspace, file);
    if r.starts_with('-') {
        format!("./{r}")
    } else {
        r
    }
}

/// Where a shell's script is in argv.
enum ScriptAt {
    /// One argument (sh family, after `-c`).
    Arg(usize),
    /// Every argument from here on (cmd `/C`, PowerShell `-Command`).
    Rest(usize),
}

fn script_start(words: &[String]) -> Option<ScriptAt> {
    let name = Path::new(words.first()?)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
            // `-c`, or a flag cluster holding c (`-ec`, `-lc`).
            let flag = words
                .iter()
                .skip(1)
                .position(|w| w.starts_with('-') && !w.starts_with("--") && w[1..].contains('c'))?;
            Some(ScriptAt::Arg(flag + 2))
        }
        "cmd" => {
            let flag = words
                .iter()
                .skip(1)
                .position(|w| w.eq_ignore_ascii_case("/c") || w.eq_ignore_ascii_case("/k"))?;
            Some(ScriptAt::Rest(flag + 2))
        }
        "powershell" | "pwsh" => {
            let flag = words.iter().skip(1).position(|w| {
                let l = w.to_ascii_lowercase();
                l == "-c" || l == "-command" || l == "-encodedcommand"
            })?;
            Some(ScriptAt::Rest(flag + 2))
        }
        _ => None,
    }
}

/// The argv for `command` and `file`: `{crate}` and `{file}` are replaced
/// inside single argv elements, never re-split and never seen by a shell.
/// A `-p {crate}` whose crate cannot be found is dropped (the command runs
/// wide). A crate name outside `[A-Za-z0-9_-]` is refused.
pub fn resolve(
    command: &str,
    workspace: &Path,
    file: Option<&PathBuf>,
) -> Result<Vec<String>, BriefError> {
    let fail = |text: &str, reason: String| BriefError {
        line: 0,
        text: text.to_string(),
        reason,
    };
    let words = split(command).map_err(|r| fail(command, r))?;
    // `sh -c "pytest;{file}"` would hand the path to a shell. For the sh
    // family the script is the argument after `-c` (positional arguments
    // after it stay safe: `sh -c 'pytest "$1"' _ {file}`); for cmd `/C` and
    // PowerShell `-Command` everything after the flag is script.
    if let Some(i) = script_start(&words) {
        let (from, to) = match i {
            ScriptAt::Arg(i) => (i, i + 1),
            ScriptAt::Rest(i) => (i, words.len()),
        };
        let has = |w: &String| w.contains("{file}") || w.contains("{crate}");
        if words.get(from..to).is_some_and(|ws| ws.iter().any(has)) {
            return Err(fail(
                command,
                "a placeholder inside a shell script would reach the shell; pass it as its own \
                 argument: sh -c 'pytest \"$1\"' _ {file}"
                    .to_string(),
            ));
        }
    }
    let krate = if command.contains("{crate}") {
        // In a workspace, only a member crate: an excluded crate or a
        // fixture under `tests/` falls back to the whole workspace.
        let members = workspace_members(workspace);
        let owner = file.and_then(|f| {
            if members.is_empty() {
                crate_of(workspace, f)
            } else {
                member_crate_of(workspace, &members, f)
            }
        });
        match owner {
            Some(c) if valid_crate(&c) => Some(c),
            Some(c) => {
                return Err(fail(
                    &c,
                    "crate name has characters outside [A-Za-z0-9_-]".to_string(),
                ));
            }
            None => None,
        }
    } else {
        None
    };
    let path = file.map(|f| safe_path(workspace, f)).unwrap_or_default();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    for w in words {
        if w.contains("{crate}") {
            match &krate {
                Some(c) => out.push(w.replace("{crate}", c)),
                None => {
                    if w == "{crate}"
                        && matches!(out.last().map(String::as_str), Some("-p" | "--package"))
                    {
                        out.pop();
                    }
                }
            }
            continue;
        }
        if w.contains("{file}") {
            if !path.is_empty() {
                out.push(w.replace("{file}", &path));
            }
            continue;
        }
        out.push(w);
    }
    Ok(out)
}
