//! Jupyter notebooks (`.ipynb`, nbformat 4) for `read`, `edit` and `grep`:
//! cells instead of JSON. Outputs are summarised and never shown whole.

use serde_json::{Map, Value, json};

use crate::tools::floor_boundary;
use crate::{Limits, ToolError, ToolOutcome};

/// Traceback lines shown for an error output.
const TRACE_LINES: usize = 5;
/// Longest error line shown, in bytes.
const ERR_CLIP: usize = 200;

/// A parsed nbformat 4 notebook and how its file was laid out.
pub struct Notebook {
    root: Value,
    indent: Option<usize>,
    final_newline: bool,
}

/// What an edit of a notebook produced.
pub struct Edited {
    /// The whole new file.
    pub text: String,
    /// The cells' source diff, `@@ cell N` then `-`/`+` lines.
    pub diff: Vec<String>,
    /// One line for the transcript.
    pub summary: String,
    /// The edit's own report: replacements, or the cell added or deleted.
    pub pairs: Vec<(&'static str, Value)>,
}

/// What an edit asks for.
pub struct Request<'a> {
    pub old: &'a str,
    pub new: &'a str,
    pub all: bool,
    pub cell: Option<u32>,
    pub new_cell: Option<&'a Value>,
    pub delete_cell: Option<u32>,
}

pub fn is_ipynb(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ipynb"))
}

/// The notebook in `text` when `path` is a `.ipynb` file that parses.
pub fn open(path: &std::path::Path, text: &str) -> Option<Notebook> {
    if is_ipynb(path) {
        Notebook::parse(text).ok()
    } else {
        None
    }
}

/// The source of a cell: a string, or an array of strings joined.
fn source_of(cell: &Value) -> String {
    match cell.get("source") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// `text` as the array of lines Jupyter writes (each keeps its newline).
fn source_value(text: &str) -> Value {
    Value::Array(
        text.split_inclusive('\n')
            .map(|l| Value::String(l.to_string()))
            .collect(),
    )
}

fn kind_of(cell: &Value) -> &str {
    cell.get("cell_type")
        .and_then(Value::as_str)
        .unwrap_or("raw")
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// `text` without terminal colour codes.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    format!("{}…", &s[..floor_boundary(s, max)])
}

fn size(bytes: usize) -> String {
    if bytes >= 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

fn lines_of(text: &str) -> String {
    let n = text.lines().count();
    format!("{n} line{} text", if n == 1 { "" } else { "s" })
}

/// One summary line per output; nothing of an image or a long text.
fn output_lines(cell: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(outputs) = cell.get("outputs").and_then(Value::as_array) else {
        return out;
    };
    for o in outputs {
        match o.get("output_type").and_then(Value::as_str) {
            Some("stream") => {
                let t = text_of(o.get("text").unwrap_or(&Value::Null));
                out.push(format!("output: {}", lines_of(&t)));
            }
            Some("error") => {
                let name = o.get("ename").and_then(Value::as_str).unwrap_or("error");
                let val = o.get("evalue").and_then(Value::as_str).unwrap_or("");
                let head = strip_ansi(&format!("{name}: {val}"));
                let head = head.lines().next().unwrap_or("").to_string();
                out.push(format!("output: error {}", clip(&head, ERR_CLIP)));
                let trace: Vec<String> = o
                    .get("traceback")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .map(|t| strip_ansi(&t))
                    .map(|t| t.lines().map(str::to_string).collect())
                    .unwrap_or_default();
                for l in trace
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .take(TRACE_LINES)
                {
                    out.push(format!("  {}", clip(l, ERR_CLIP)));
                }
            }
            _ => {
                let Some(data) = o.get("data").and_then(Value::as_object) else {
                    out.push("output: (no data)".to_string());
                    continue;
                };
                for (mime, v) in data {
                    let body = text_of(v);
                    if mime == "text/plain" {
                        out.push(format!("output: {}", lines_of(&body)));
                    } else if mime.starts_with("image/") {
                        // Base64 holds three bytes in four characters.
                        let raw = body.trim().len() / 4 * 3;
                        out.push(format!("output: {mime} {}", size(raw)));
                    } else {
                        let len = if v.is_string() || v.is_array() {
                            body.len()
                        } else {
                            v.to_string().len()
                        };
                        out.push(format!("output: {mime} {}", size(len)));
                    }
                }
            }
        }
    }
    out
}

impl Notebook {
    /// A notebook from `text`, or why it is not one.
    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value =
            serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))?;
        match root.get("nbformat").and_then(Value::as_u64) {
            Some(4) => {}
            Some(n) => return Err(format!("nbformat {n}, only 4 is read as cells")),
            None => return Err("no nbformat field".to_string()),
        }
        if !root.get("cells").is_some_and(Value::is_array) {
            return Err("no cells array".to_string());
        }
        // Jupyter writes one space per level; keep whatever the file used.
        let second = text.lines().nth(1).unwrap_or("");
        let spaces = second.len() - second.trim_start_matches(' ').len();
        let indent = if text.trim_end().contains('\n') {
            Some(spaces.clamp(1, 8))
        } else {
            None
        };
        Ok(Self {
            root,
            indent,
            final_newline: text.ends_with('\n'),
        })
    }

    fn cells(&self) -> &[Value] {
        self.root["cells"].as_array().map_or(&[], Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        self.cells().len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells().is_empty()
    }

    /// The cell sources, in order.
    pub fn sources(&self) -> Vec<String> {
        self.cells().iter().map(source_of).collect()
    }

    fn language(&self) -> String {
        let m = &self.root["metadata"];
        m["language_info"]["name"]
            .as_str()
            .or_else(|| m["kernelspec"]["language"].as_str())
            .unwrap_or("python")
            .to_string()
    }

    fn title(&self, i: usize) -> String {
        let c = &self.cells()[i];
        match kind_of(c) {
            "code" => format!("cell {} (code, {})", i + 1, self.language()),
            k => format!("cell {} ({k})", i + 1),
        }
    }

    /// Cell `i` (0-based): its title, numbered source lines, output summary.
    fn block(&self, i: usize) -> String {
        let c = &self.cells()[i];
        let src = source_of(c);
        let lines: Vec<&str> = src.lines().collect();
        let w = lines.len().to_string().len();
        let mut s = format!("{}\n", self.title(i));
        if lines.is_empty() {
            s.push_str("(empty)\n");
        }
        for (n, l) in lines.iter().enumerate() {
            s.push_str(&format!("{:>w$}│{l}\n", n + 1));
        }
        for o in output_lines(c) {
            s.push_str(&o);
            s.push('\n');
        }
        s
    }

    /// Cells `from..=to` (1-based) while they fit in `max_bytes` and
    /// `max_lines`; the first cell is always shown, cut if it alone is
    /// too long. Returns the text and the last cell shown.
    fn render(
        &self,
        from: usize,
        to: usize,
        max_bytes: usize,
        max_lines: usize,
    ) -> (String, usize) {
        let mut out = String::new();
        let mut last = from - 1;
        let mut lines = 0;
        for n in from..=to {
            let b = self.block(n - 1);
            let l = b.lines().count();
            if last >= from && (out.len() + b.len() > max_bytes || lines + l > max_lines) {
                break;
            }
            if last < from && b.len() > max_bytes {
                let cut = floor_boundary(&b, max_bytes);
                out.push_str(&b[..cut]);
                out.push('\n');
                last = n;
                break;
            }
            out.push_str(&b);
            lines += l;
            last = n;
        }
        (out, last)
    }

    /// The cell list as TOON, the first line of each source.
    fn outline(&self) -> String {
        let rows: Vec<Value> = (0..self.len())
            .take(crate::outline::MAX_ROWS)
            .map(|i| {
                let src = source_of(&self.cells()[i]);
                let first = src.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                json!({
                    "cell": i + 1,
                    "kind": kind_of(&self.cells()[i]),
                    "first": clip(first.trim(), 80),
                })
            })
            .collect();
        let mut doc = json!({ "cells": rows });
        if self.len() > crate::outline::MAX_ROWS {
            doc["more"] = Value::from(self.len() - crate::outline::MAX_ROWS);
        }
        let mut out = govrun_toon::to_toon(&doc);
        out.push('\n');
        out
    }

    /// Back to the file's text, laid out as it was.
    fn to_text(&self) -> String {
        let mut text = match self.indent {
            Some(n) => {
                let pad = vec![b' '; n];
                let fmt = serde_json::ser::PrettyFormatter::with_indent(&pad);
                let mut buf = Vec::new();
                let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
                serde::Serialize::serialize(&self.root, &mut ser).expect("a Value serialises");
                String::from_utf8(buf).expect("JSON is UTF-8")
            }
            None => self.root.to_string(),
        };
        if self.final_newline {
            text.push('\n');
        }
        text
    }
}

/// The cell view for `read`. `start` and `end` select cells (1-based).
pub fn read(
    nb: &Notebook,
    shown: &str,
    start: Option<u32>,
    end: Option<u32>,
    bytes: usize,
    limits: &Limits,
) -> Result<ToolOutcome, ToolError> {
    let total = nb.len();
    let cap = limits.read_max_bytes;
    let window = limits.read_window_lines.max(1);
    let head = |range: String, extra: &[(&str, Value)]| {
        let mut pairs: Vec<(&str, Value)> = vec![
            ("file", shown.into()),
            ("notebook", true.into()),
            ("cells", range.into()),
            ("total", total.into()),
        ];
        pairs.extend(extra.iter().cloned());
        let mut h = govrun_toon::inline(&pairs);
        h.push('\n');
        h
    };
    if total == 0 {
        return Ok(ToolOutcome::new(
            head("0-0".into(), &[]),
            format!("read {shown} (notebook, no cells)"),
        ));
    }
    if start.is_some() || end.is_some() {
        let from = start.unwrap_or(1).max(1) as usize;
        if from > total {
            return Err(ToolError::BadInput(format!(
                "start {from} is past the last cell ({total} cells)"
            )));
        }
        let to = end.map_or(total, |e| e as usize).clamp(from, total);
        let (body, last) = nb.render(from, to, cap, usize::MAX);
        let extra: Vec<(&str, Value)> = if last < to {
            vec![("next", (last + 1).into())]
        } else {
            Vec::new()
        };
        return Ok(ToolOutcome::new(
            head(format!("{from}-{last}"), &extra) + &body,
            format!("read {shown} cells {from}-{last} of {total}"),
        ));
    }
    let (all, last) = nb.render(1, total, cap, limits.outline_threshold_lines);
    if last == total {
        return Ok(ToolOutcome::new(
            head(format!("1-{total}"), &[]) + &all,
            format!("read {shown} cells 1-{total} of {total}"),
        ));
    }
    let (win, last) = nb.render(1, total, cap, window);
    let mut body = head(
        format!("1-{last}"),
        &[
            ("bytes", bytes.into()),
            ("next", (last + 1).into()),
            (
                "long",
                "cell list, then the first cells; ask for cells with start and end".into(),
            ),
        ],
    );
    body.push_str(&nb.outline());
    body.push_str(&win);
    Ok(ToolOutcome::new(
        body,
        format!("read {shown} (notebook outline) cells 1-{last} of {total}"),
    ))
}

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError::BadInput(msg.into())
}

fn cell_diff(n: usize, before: &str, after: &str, out: &mut Vec<String>) {
    out.push(format!("@@ cell {n}"));
    out.extend(
        crate::linediff::diff_text(before, after)
            .into_iter()
            .filter(|l| !l.starts_with("@@")),
    );
}

/// Applies `req` to the notebook in `original`.
pub fn edit(original: &str, req: &Request<'_>) -> Result<Edited, ToolError> {
    let mut nb = Notebook::parse(original).map_err(|why| {
        bad(format!(
            "not edited as a notebook: {why}; use write to replace the whole file"
        ))
    })?;
    let forms = usize::from(!req.old.is_empty())
        + usize::from(req.new_cell.is_some())
        + usize::from(req.delete_cell.is_some());
    if forms != 1 {
        return Err(bad(
            "give one of: old and new (a cell's text), new_cell, or delete_cell",
        ));
    }
    let total = nb.len();
    let mut diff = Vec::new();
    let (summary, pairs): (String, Vec<(&'static str, Value)>);
    if let Some(n) = req.delete_cell {
        let n = n as usize;
        if n == 0 || n > total {
            return Err(bad(format!(
                "delete_cell {n}: the notebook has {total} cells"
            )));
        }
        let cell = nb.root["cells"]
            .as_array_mut()
            .expect("cells")
            .remove(n - 1);
        diff.push(format!("@@ cell {n} deleted"));
        diff.extend(source_of(&cell).lines().map(|l| format!("-{l}")));
        summary = format!("deleted cell {n} ({})", kind_of(&cell));
        pairs = vec![("deleted_cell", n.into())];
    } else if let Some(spec) = req.new_cell {
        let after = spec.get("after").and_then(Value::as_u64);
        let kind = spec.get("kind").and_then(Value::as_str);
        let source = spec.get("source").and_then(Value::as_str);
        let (Some(after), Some(kind), Some(source)) = (after, kind, source) else {
            return Err(bad(
                "new_cell needs after (0 for the start), kind (code or markdown) and source",
            ));
        };
        let after = after as usize;
        if after > total {
            return Err(bad(format!(
                "new_cell after {after}: the notebook has {total} cells"
            )));
        }
        let mut cell = Map::new();
        match kind {
            "code" => {
                cell.insert("cell_type".into(), "code".into());
                cell.insert("execution_count".into(), Value::Null);
                cell.insert("metadata".into(), json!({}));
                cell.insert("outputs".into(), json!([]));
            }
            "markdown" => {
                cell.insert("cell_type".into(), "markdown".into());
                cell.insert("metadata".into(), json!({}));
            }
            other => return Err(bad(format!("kind `{other}`: use code or markdown"))),
        }
        cell.insert("source".into(), source_value(source));
        // nbformat 4.5 cells carry an id that is unique in the notebook.
        if nb.root["nbformat_minor"].as_u64().unwrap_or(0) >= 5 {
            let taken: Vec<&str> = nb.cells().iter().filter_map(|c| c["id"].as_str()).collect();
            let id = (1..)
                .map(|n| format!("govrun-{n}"))
                .find(|id| !taken.contains(&id.as_str()))
                .expect("an unused id");
            cell.insert("id".into(), id.into());
        }
        nb.root["cells"]
            .as_array_mut()
            .expect("cells")
            .insert(after, Value::Object(cell));
        diff.push(format!("@@ cell {} added ({kind})", after + 1));
        diff.extend(source.lines().map(|l| format!("+{l}")));
        summary = format!("added {kind} cell {}", after + 1);
        pairs = vec![("added_cell", (after + 1).into())];
    } else {
        let cells: Vec<usize> = match req.cell {
            Some(c) => {
                let c = c as usize;
                if c == 0 || c > total {
                    return Err(bad(format!("cell {c}: the notebook has {total} cells")));
                }
                vec![c - 1]
            }
            None => (0..total).collect(),
        };
        let sources = nb.sources();
        let hit: Vec<(usize, usize)> = cells
            .iter()
            .map(|&i| (i, sources[i].matches(req.old).count()))
            .filter(|(_, n)| *n > 0)
            .collect();
        let matches: usize = hit.iter().map(|(_, n)| n).sum();
        if matches == 0 {
            let text = cells
                .iter()
                .map(|&i| sources[i].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Err(ToolError::NoMatch {
                closest: crate::tools::edit::closest(&text, req.old),
            });
        }
        if matches > 1 && !req.all {
            let names: Vec<String> = hit.iter().map(|(i, _)| (i + 1).to_string()).collect();
            return Err(bad(if hit.len() > 1 {
                format!(
                    "old text matches {matches} times, in cells {}; give cell or add context",
                    names.join(", ")
                )
            } else {
                format!(
                    "old text matches {matches} times in cell {}; add context or set all",
                    names[0]
                )
            }));
        }
        let mut done = 0;
        for (i, n) in hit {
            let before = &sources[i];
            let after = if req.all {
                before.replace(req.old, req.new)
            } else {
                before.replacen(req.old, req.new, 1)
            };
            done += if req.all { n } else { 1 };
            cell_diff(i + 1, before, &after, &mut diff);
            let c = &mut nb.root["cells"][i];
            c["source"] = source_value(&after);
            if kind_of(c) == "code" {
                c["execution_count"] = Value::Null;
            }
            if !req.all {
                break;
            }
        }
        summary = format!("{done} replacement{}", if done == 1 { "" } else { "s" });
        pairs = vec![("replacements", done.into())];
    }
    Ok(Edited {
        text: nb.to_text(),
        diff,
        summary,
        pairs,
    })
}
