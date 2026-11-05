//! `lsp`: exact answers from a language server that is already installed.
//! Servers are found on PATH, never installed or downloaded; one per
//! language, started on first use in the workspace root and ended with
//! the toolbox (the session). Results use the grep tool's shape.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::lsp_client::{Client, RpcError};
use super::{floor_boundary, is_binary};
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

/// Longest line or message shown, in bytes (the grep tool's clip).
const MAX_LINE: usize = 300;
const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_HOVER: usize = 4000;
/// Waits: one call, and the server's start-up (rust-analyzer indexes).
const CALL_WAIT: Duration = Duration::from_secs(30);
const INIT_WAIT: Duration = Duration::from_secs(20);
const BUSY: &str = "indexing · try again";

/// A language server GovRun knows how to talk to when it is installed.
pub struct ServerDef {
    pub language: &'static str,
    pub bin: &'static str,
    pub args: &'static [&'static str],
    pub exts: &'static [&'static str],
    pub install: &'static str,
}

pub const SERVERS: [ServerDef; 4] = [
    ServerDef {
        language: "rust",
        bin: "rust-analyzer",
        args: &[],
        exts: &["rs"],
        install: "rustup component add rust-analyzer",
    },
    ServerDef {
        language: "python",
        bin: "pyright-langserver",
        args: &["--stdio"],
        exts: &["py"],
        install: "npm install -g pyright",
    },
    ServerDef {
        language: "typescript",
        bin: "typescript-language-server",
        args: &["--stdio"],
        exts: &["ts", "tsx", "js", "jsx"],
        install: "npm install -g typescript-language-server typescript",
    },
    ServerDef {
        language: "go",
        bin: "gopls",
        args: &[],
        exts: &["go"],
        install: "go install golang.org/x/tools/gopls@latest",
    },
];

/// `bin` in the folders of `path`, when it is a file one may run.
pub fn find_on_path(bin: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        let names = [bin.to_string(), format!("{bin}.exe"), format!("{bin}.cmd")];
        names.iter().map(|n| dir.join(n)).find(|p| runnable(p))
    })
}

fn runnable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// The servers found in `path` (the process PATH when `None`), by binary name.
pub fn servers_found(path: Option<&OsStr>) -> Vec<&'static str> {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let path = path.unwrap_or(&own);
    SERVERS
        .iter()
        .filter(|s| find_on_path(s.bin, path).is_some())
        .map(|s| s.bin)
        .collect()
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Definition,
    References,
    Hover,
    Symbols,
    Diagnostics,
    Servers,
}

impl Action {
    fn word(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::References => "references",
            Self::Hover => "hover",
            Self::Symbols => "symbols",
            Self::Diagnostics => "diagnostics",
            Self::Servers => "servers",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    action: Action,
    path: Option<String>,
    line: Option<usize>,
    col: Option<usize>,
    query: Option<String>,
}

pub struct LspTool {
    limits: Arc<Limits>,
    /// Where servers are looked for (the process PATH unless set).
    path: Option<OsString>,
    init_wait: Duration,
    call_wait: Duration,
    /// The session's running servers, by language. Dropped with the tool.
    clients: Arc<AsyncMutex<HashMap<&'static str, Arc<Client>>>>,
}

impl LspTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self {
            limits,
            path: None,
            init_wait: INIT_WAIT,
            call_wait: CALL_WAIT,
            clients: Arc::default(),
        }
    }

    /// Looks for servers in `path` instead of the process PATH (tests).
    pub fn with_path(mut self, path: OsString) -> Self {
        self.path = Some(path);
        self
    }

    /// Replaces the start-up and per-call waits (tests).
    pub fn with_waits(mut self, init: Duration, call: Duration) -> Self {
        self.init_wait = init;
        self.call_wait = call;
        self
    }

    fn search_path(&self) -> OsString {
        self.path
            .clone()
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default()
    }

    fn def_for(path: &Path) -> Option<&'static ServerDef> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        SERVERS.iter().find(|s| s.exts.contains(&ext.as_str()))
    }

    /// The running server for `def`, started on first use.
    async fn client(
        &self,
        def: &'static ServerDef,
        bin: &Path,
        root: &Path,
    ) -> Result<Arc<Client>, ToolError> {
        let mut clients = self.clients.lock().await;
        if let Some(c) = clients.get(def.language) {
            return Ok(c.clone());
        }
        let mut env: Vec<(String, String)> = [
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TEMP",
            "TMP",
            "SystemRoot",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "GOPATH",
            "GOROOT",
            "GOFLAGS",
            "GOCACHE",
            "GOMODCACHE",
            "NODE_PATH",
            "VIRTUAL_ENV",
        ]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
        env.push((
            "PATH".into(),
            self.search_path().to_string_lossy().into_owned(),
        ));
        // Server caches go to the system temp folder, not the workspace.
        let cache = std::env::temp_dir().join("govrun-lsp");
        for k in ["XDG_CACHE_HOME", "GOCACHE"] {
            if !env.iter().any(|(n, _)| n == k) {
                env.push((k.into(), cache.join(k).to_string_lossy().into_owned()));
            }
        }
        let client = Client::spawn(bin, def.args, root, env)
            .map_err(|e| ToolError::Unavailable(format!("{} did not start: {e}", def.bin)))?;
        let uri = path_to_uri(root);
        let init = json!({
            "processId": std::process::id(),
            "rootUri": uri,
            "workspaceFolders": [{"uri": uri, "name": "workspace"}],
            "capabilities": {
                "textDocument": {
                    "publishDiagnostics": {},
                    "hover": {"contentFormat": ["plaintext", "markdown"]},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                },
                "workspace": {"symbol": {}, "workspaceFolders": true},
                "window": {"workDoneProgress": true},
            },
        });
        match client.request("initialize", init, self.init_wait).await {
            Ok(_) => {}
            Err(e) if e.is_busy() => return Err(ToolError::Unavailable(BUSY.into())),
            Err(_) => {
                let err = client.stderr_head();
                let err = err.lines().next().unwrap_or("").trim();
                return Err(ToolError::Unavailable(format!(
                    "{} stopped at start-up {err}",
                    def.bin
                )));
            }
        }
        client
            .notify("initialized", json!({}))
            .await
            .map_err(ToolError::Io)?;
        let client = Arc::new(client);
        clients.insert(def.language, client.clone());
        Ok(client)
    }
}

// --- paths, positions, rows --------------------------------------------

fn path_to_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(out).ok()?;
    // `/C:/x` on Windows.
    let drive = s.as_bytes().get(2) == Some(&b':') && s.starts_with('/');
    Some(if cfg!(windows) && drive {
        s[1..].to_string()
    } else {
        s
    })
}

/// A 1-based character column to UTF-16 units (0-based), and back.
fn to_utf16(line: &str, col1: usize) -> usize {
    line.chars()
        .take(col1.saturating_sub(1))
        .map(char::len_utf16)
        .sum()
}

fn from_utf16(line: &str, units: usize) -> usize {
    let mut n = 0;
    for (i, c) in line.chars().enumerate() {
        if n >= units {
            return i + 1;
        }
        n += c.len_utf16();
    }
    line.chars().count() + 1
}

fn clip(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one[..floor_boundary(&one, MAX_LINE)].to_string()
}

fn read_text(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    (!is_binary(&bytes)).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// One place a server named: a uri, a 0-based line, a UTF-16 column, and
/// the words to show when the line's own text is not the answer.
struct Spot {
    uri: String,
    line: usize,
    col: usize,
    label: Option<String>,
}

fn spot_at(uri: &str, range: &Value, label: Option<String>) -> Spot {
    Spot {
        uri: uri.to_string(),
        line: range["start"]["line"].as_u64().unwrap_or(0) as usize,
        col: range["start"]["character"].as_u64().unwrap_or(0) as usize,
        label,
    }
}

/// Locations from `Location`, `Location[]` or `LocationLink[]`.
fn locations(v: &Value) -> Vec<Spot> {
    match v {
        Value::Array(a) => a.iter().flat_map(locations).collect(),
        Value::Object(_) => {
            if let Some(uri) = v["targetUri"].as_str() {
                let r = if v["targetSelectionRange"].is_object() {
                    &v["targetSelectionRange"]
                } else {
                    &v["targetRange"]
                };
                vec![spot_at(uri, r, None)]
            } else if let Some(uri) = v["uri"].as_str() {
                vec![spot_at(uri, &v["range"], None)]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

const KINDS: [&str; 26] = [
    "file",
    "module",
    "namespace",
    "package",
    "class",
    "method",
    "property",
    "field",
    "constructor",
    "enum",
    "interface",
    "function",
    "variable",
    "constant",
    "string",
    "number",
    "boolean",
    "array",
    "object",
    "key",
    "null",
    "enum member",
    "struct",
    "event",
    "operator",
    "type parameter",
];

/// Symbols from `DocumentSymbol[]` (nested) or `SymbolInformation[]`.
fn symbols(v: &Value, doc_uri: &str, out: &mut Vec<Spot>) {
    for s in v.as_array().into_iter().flatten() {
        let kind = s["kind"]
            .as_u64()
            .and_then(|k| KINDS.get((k as usize).wrapping_sub(1)));
        let label = format!(
            "{} {}",
            kind.copied().unwrap_or("symbol"),
            s["name"].as_str().unwrap_or("")
        );
        if s["selectionRange"].is_object() {
            out.push(spot_at(doc_uri, &s["selectionRange"], Some(label)));
            symbols(&s["children"], doc_uri, out);
        } else if let Some(uri) = s["location"]["uri"].as_str() {
            out.push(spot_at(uri, &s["location"]["range"], Some(label)));
        }
    }
}

/// Text of a hover's `contents` (string, markup, or a list of them).
fn hover_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(hover_text).collect::<Vec<_>>().join("\n"),
        Value::Object(_) => c["value"].as_str().unwrap_or("").to_string(),
        _ => String::new(),
    }
}

fn toon(doc: Map<String, Value>) -> String {
    let mut text = govrun_toon::to_toon(&Value::Object(doc));
    text.push('\n');
    text
}

fn outcome(doc: Map<String, Value>, summary: String) -> ToolOutcome {
    ToolOutcome::new(toon(doc), summary)
}

fn note(why: &str) -> ToolOutcome {
    let mut m = Map::new();
    m.insert("note".into(), json!(why));
    outcome(m, format!("lsp · {why}"))
}

fn unavailable(why: String, install: Option<&str>) -> ToolOutcome {
    let mut m = Map::new();
    m.insert("unavailable".into(), json!(why));
    if let Some(i) = install {
        m.insert("install".into(), json!(i));
    }
    outcome(m, "lsp · no server".into())
}

#[async_trait]
impl Tool for LspTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::lsp(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let (paths, shown) = match (input.action, &input.path) {
            (Action::Servers, _) => (Vec::new(), String::new()),
            (_, Some(p)) => {
                let full = fence.resolve(p)?;
                let shown = fence.display(&full);
                (vec![full], shown)
            }
            (_, None) => return Err(ToolError::BadInput("lsp needs a path".into())),
        };
        let at = input.line.map(|l| format!(":{l}")).unwrap_or_default();
        Ok(Intent {
            kind: ToolKind::Lsp,
            summary: format!("lsp {} {shown}{at}", input.action.word())
                .trim_end()
                .to_string(),
            paths,
            writes: false,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let path = self.search_path();
        if input.action == Action::Servers {
            return Ok(servers_listing(&path));
        }
        let file = cx.fence.resolve(input.path.as_deref().unwrap_or(""))?;
        cx.check(&file)?;
        if !file.is_file() {
            return Err(ToolError::NotFound(file));
        }
        let Some(def) = Self::def_for(&file) else {
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
            return Ok(unavailable(
                format!("no language server for .{ext} files · grep is the fallback"),
                None,
            ));
        };
        let Some(bin) = find_on_path(def.bin, &path) else {
            return Ok(unavailable(
                format!("no {} on PATH · grep is the fallback", def.bin),
                Some(def.install),
            ));
        };
        let text = read_text(&file)
            .ok_or_else(|| ToolError::BadInput("not a readable text file".into()))?;
        let client = match self.client(def, &bin, cx.fence.workspace()).await {
            Ok(c) => c,
            Err(ToolError::Unavailable(m)) if m == BUSY => return Ok(note(BUSY)),
            Err(ToolError::Unavailable(m)) => {
                return Ok(unavailable(
                    format!("{m} · grep is the fallback"),
                    Some(def.install),
                ));
            }
            Err(e) => return Err(e),
        };
        let uri = path_to_uri(&file);
        let lang_id = match file.extension().and_then(|e| e.to_str()).unwrap_or("") {
            "tsx" => "typescriptreact",
            "js" => "javascript",
            "jsx" => "javascriptreact",
            _ => def.language,
        };
        let before = client.diag_count(&uri);
        let changed = client
            .sync(&uri, lang_id, &text)
            .await
            .map_err(ToolError::Io)?;
        let wait = self.call_wait;
        let doc = json!({"uri": uri});
        let pos = || {
            let line = input.line.filter(|l| *l >= 1);
            let line =
                line.ok_or_else(|| ToolError::BadInput("line is 1-based and required".into()))?;
            let text_line = text.lines().nth(line - 1).unwrap_or("");
            Ok::<_, ToolError>(
                json!({"line": line - 1, "character": to_utf16(text_line, input.col.unwrap_or(1))}),
            )
        };
        let result = match input.action {
            Action::Definition => {
                client
                    .request(
                        "textDocument/definition",
                        json!({"textDocument": doc, "position": pos()?}),
                        wait,
                    )
                    .await
            }
            Action::References => {
                let p = json!({"textDocument": doc, "position": pos()?, "context": {"includeDeclaration": true}});
                client.request("textDocument/references", p, wait).await
            }
            Action::Hover => {
                client
                    .request(
                        "textDocument/hover",
                        json!({"textDocument": doc, "position": pos()?}),
                        wait,
                    )
                    .await
            }
            Action::Symbols => match input.query.as_deref().filter(|q| !q.is_empty()) {
                Some(q) => {
                    client
                        .request("workspace/symbol", json!({"query": q}), wait)
                        .await
                }
                None => {
                    client
                        .request(
                            "textDocument/documentSymbol",
                            json!({"textDocument": doc}),
                            wait,
                        )
                        .await
                }
            },
            Action::Diagnostics => {
                let after = if changed {
                    before
                } else {
                    client.diag_count(&uri).saturating_sub(1)
                };
                return Ok(
                    match client
                        .diagnostics(&uri, after, wait.min(Duration::from_secs(10)))
                        .await
                    {
                        Some(list) => diagnostics_outcome(cx.fence, &file, &text, &list),
                        None => note(BUSY),
                    },
                );
            }
            Action::Servers => unreachable!(),
        };
        let value = match result {
            Ok(v) => v,
            Err(RpcError::Closed) => {
                self.clients.lock().await.remove(def.language);
                return Ok(unavailable(
                    format!("{} stopped · grep is the fallback", def.bin),
                    Some(def.install),
                ));
            }
            Err(e) if e.is_busy() => return Ok(note(BUSY)),
            Err(RpcError::Server { message, .. }) => {
                return Ok(unavailable(
                    format!("{} said: {}", def.bin, clip(&message)),
                    None,
                ));
            }
            Err(_) => return Ok(note(BUSY)),
        };
        if input.action == Action::Hover {
            let t = hover_text(&value["contents"]);
            let t = t[..floor_boundary(&t, MAX_HOVER)].trim().to_string();
            let mut m = Map::new();
            m.insert(
                "text".into(),
                json!(if t.is_empty() {
                    "no hover information"
                } else {
                    &t
                }),
            );
            return Ok(outcome(m, "lsp hover".into()));
        }
        let mut spots = Vec::new();
        if input.action == Action::Symbols {
            symbols(&value, &uri, &mut spots);
        } else {
            spots = locations(&value);
        }
        let n = spots.len();
        let word = input.action.word();
        Ok(matches_outcome(cx, spots, word, n))
    }
}

fn matches_outcome(cx: &ToolCx<'_>, spots: Vec<Spot>, word: &str, total: usize) -> ToolOutcome {
    let cap = cx.limits.grep_max_matches.max(1);
    let mut files: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
    let mut rows = Vec::new();
    let mut refused = 0usize;
    for s in spots {
        let Some(full) = uri_to_path(&s.uri).and_then(|p| cx.fence.resolve(&p).ok()) else {
            refused += 1;
            continue;
        };
        if rows.len() >= cap {
            continue;
        }
        let lines = files
            .entry(full.clone())
            .or_insert_with(|| read_text(&full).map(|t| t.lines().map(str::to_string).collect()));
        let line_text = lines
            .as_ref()
            .and_then(|l| l.get(s.line))
            .map(String::as_str)
            .unwrap_or("");
        let mut m = Map::new();
        m.insert("file".into(), json!(cx.fence.display(&full)));
        m.insert("line".into(), json!(s.line + 1));
        m.insert("col".into(), json!(from_utf16(line_text, s.col)));
        m.insert(
            "text".into(),
            json!(clip(s.label.as_deref().unwrap_or(line_text))),
        );
        rows.push(m);
    }
    let capped = total - refused > rows.len();
    let shown = rows.len();
    let opts = govrun_toon::Opts::default();
    let (mut table, mut wide) = (Vec::new(), Vec::new());
    for m in rows {
        let cells: Vec<&Value> = m.values().collect();
        if opts.indent + govrun_toon::row_width(&cells, &opts) > opts.max_row {
            wide.push(Value::Object(m));
        } else {
            table.push(Value::Object(m));
        }
    }
    let mut doc = Map::new();
    doc.insert("matches".into(), Value::Array(table));
    if !wide.is_empty() {
        doc.insert("wide".into(), Value::Array(wide));
    }
    if capped {
        doc.insert("capped".into(), json!(true));
        doc.insert("hint".into(), json!("narrow with a path or a query"));
    }
    if refused > 0 {
        doc.insert(
            "refused".into(),
            json!(format!("{refused} outside the workspace")),
        );
    }
    outcome(doc, format!("lsp {word} → {shown} matches"))
}

fn diagnostics_outcome(fence: &Fence, file: &Path, text: &str, list: &[Value]) -> ToolOutcome {
    let shown = fence.display(file);
    let rows: Vec<Value> = list
        .iter()
        .take(200)
        .map(|d| {
            let line = d["range"]["start"]["line"].as_u64().unwrap_or(0) as usize;
            let units = d["range"]["start"]["character"].as_u64().unwrap_or(0) as usize;
            let col = from_utf16(text.lines().nth(line).unwrap_or(""), units);
            let severity = ["error", "warning", "info", "hint"]
                .get((d["severity"].as_u64().unwrap_or(1) as usize).wrapping_sub(1))
                .copied()
                .unwrap_or("error");
            json!({
                "file": shown, "line": line + 1, "col": col, "severity": severity,
                "message": clip(d["message"].as_str().unwrap_or("")),
                "source": d["source"].as_str().unwrap_or(""),
            })
        })
        .collect();
    let n = rows.len();
    let mut m = Map::new();
    m.insert("diagnostics".into(), Value::Array(rows));
    if list.len() > n {
        m.insert("capped".into(), json!(true));
    }
    outcome(m, format!("lsp diagnostics → {n}"))
}

fn servers_listing(path: &OsStr) -> ToolOutcome {
    let rows: Vec<Value> = SERVERS
        .iter()
        .map(|s| {
            let found = find_on_path(s.bin, path);
            json!({
                "server": s.bin,
                "files": s.exts.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" "),
                "found": found.is_some(),
                "install": if found.is_some() { "" } else { s.install },
            })
        })
        .collect();
    let mut m = Map::new();
    m.insert("servers".into(), Value::Array(rows));
    outcome(m, "lsp servers".into())
}
