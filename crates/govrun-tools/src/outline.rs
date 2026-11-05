//! File outline: symbols with line ranges, found by per-language patterns.
//! Used by `read` for long files so the model can ask for the right range.

use std::sync::LazyLock;

use regex::Regex;

/// Maximum rows in an outline before the rest is summarised.
pub const MAX_ROWS: usize = 120;
const MARKER_EVERY: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub start: usize,
    pub end: usize,
    pub kind: String,
    pub name: String,
    indent: usize,
}

static RUST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(\s*)(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|const|unsafe|default|extern(?:\s+"[^"]*")?)\s+)*(fn|struct|enum|trait|impl|mod|const|static|type|union)\b(.*)$"#,
    )
    .expect("rust pattern")
});
static PY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\s*)(async\s+def|def|class)\s+([A-Za-z_]\w*)").expect("python pattern")
});
static JS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(\s*)(export\s+(?:default\s+)?)?(?:declare\s+)?(?:async\s+)?(function\*?|class|const|interface|type|enum)\s+([A-Za-z_$][\w$]*)",
    )
    .expect("js pattern")
});
static GO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\s*)(func|type)\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)").expect("go pattern")
});
static MD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(#{1,6})\s+(.+?)\s*#*\s*$").expect("markdown pattern"));
static TOML_TABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\[?\s*([^\]]+?)\s*\]\]?").expect("toml table pattern"));
static TOP_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^([A-Za-z0-9_\-"'.]+)\s*[=:]"#).expect("top-level key pattern"));
static IDENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)").expect("ident"));

fn indent_of(s: &str) -> usize {
    s.chars()
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum::<usize>()
}

fn rust_name(kind: &str, rest: &str) -> String {
    if kind == "impl" {
        let r = rest.split('{').next().unwrap_or("").trim();
        return r.chars().take(80).collect();
    }
    IDENT
        .captures(rest)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

/// Symbols in `text` for a file with extension `ext` (lowercase, no dot).
pub fn symbols(ext: &str, text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    let mut syms: Vec<Symbol> = Vec::new();
    let mut push = |line: usize, indent: usize, kind: &str, name: String| {
        syms.push(Symbol {
            start: line + 1,
            end: 0,
            kind: kind.to_string(),
            name,
            indent,
        });
    };
    match ext {
        "rs" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = RUST.captures(l) {
                    let kind = &c[2];
                    let name = rust_name(kind, &c[3]);
                    if kind != "impl" && name.is_empty() {
                        continue;
                    }
                    push(i, indent_of(&c[1]), kind, name);
                }
            }
        }
        "py" | "pyi" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = PY.captures(l) {
                    let kind = c[2].split_whitespace().collect::<Vec<_>>().join(" ");
                    push(i, indent_of(&c[1]), &kind, c[3].to_string());
                }
            }
        }
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = JS.captures(l) {
                    let exported = c.get(2).is_some();
                    let kind = c[3].trim_end_matches('*');
                    if kind == "const" && !exported {
                        continue;
                    }
                    let kind = if exported {
                        format!("export {kind}")
                    } else {
                        kind.to_string()
                    };
                    push(i, indent_of(&c[1]), &kind, c[4].to_string());
                }
            }
        }
        "go" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = GO.captures(l) {
                    push(i, indent_of(&c[1]), &c[2], c[3].to_string());
                }
            }
        }
        "md" | "markdown" => {
            let mut fenced = false;
            for (i, l) in lines.iter().enumerate() {
                if l.trim_start().starts_with("```") {
                    fenced = !fenced;
                    continue;
                }
                if fenced {
                    continue;
                }
                if let Some(c) = MD.captures(l) {
                    let level = c[1].len();
                    push(i, level - 1, &format!("h{level}"), c[2].to_string());
                }
            }
        }
        "toml" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = TOML_TABLE.captures(l) {
                    push(i, 0, "table", c[1].to_string());
                } else if let Some(c) = TOP_KEY.captures(l) {
                    push(i, 0, "key", c[1].to_string());
                }
            }
        }
        "yaml" | "yml" => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(c) = TOP_KEY.captures(l) {
                    push(i, 0, "key", c[1].to_string());
                }
            }
        }
        _ => {
            for (i, l) in lines.iter().enumerate().step_by(MARKER_EVERY) {
                let name: String = l.trim().chars().take(40).collect();
                push(i, 0, "line", name);
            }
        }
    }
    let total = lines.len();
    for i in 0..syms.len() {
        let indent = syms[i].indent;
        let next = syms[i + 1..]
            .iter()
            .find(|s| s.indent <= indent)
            .map(|s| s.start - 1)
            .unwrap_or(total);
        syms[i].end = next.max(syms[i].start);
    }
    syms
}

/// Rendered outline: one row per symbol, capped at [`MAX_ROWS`], then totals.
pub fn outline(ext: &str, text: &str) -> String {
    let syms = symbols(ext, text);
    let mut out = String::new();
    for s in syms.iter().take(MAX_ROWS) {
        out.push_str(&format!("L{}-{}  {} {}\n", s.start, s.end, s.kind, s.name));
    }
    if syms.len() > MAX_ROWS {
        out.push_str(&format!("… and {} more\n", syms.len() - MAX_ROWS));
    }
    out.push_str(&format!(
        "total {} lines, {} bytes\n",
        text.lines().count(),
        text.len()
    ));
    out
}

/// The outline as TOON for model context: `symbols[N]{kind,lines,name}:`
/// with `lines` as `start-end`, and `more` when rows past [`MAX_ROWS`] were
/// left out. [`outline`] keeps its plain form for other callers.
pub fn toon(ext: &str, text: &str) -> String {
    let syms = symbols(ext, text);
    let rows: Vec<serde_json::Value> = syms
        .iter()
        .take(MAX_ROWS)
        .map(|s| {
            serde_json::json!({
                "kind": s.kind,
                "lines": format!("{}-{}", s.start, s.end),
                "name": s.name,
            })
        })
        .collect();
    let mut doc = serde_json::json!({ "symbols": rows });
    if syms.len() > MAX_ROWS {
        doc["more"] = serde_json::Value::from(syms.len() - MAX_ROWS);
    }
    let mut out = govrun_toon::to_toon(&doc);
    out.push('\n');
    out
}
