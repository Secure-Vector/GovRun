//! TOON (Token-Oriented Object Notation) for GovRun: a compact, lossless
//! text form of JSON data written for model context. Implemented here from
//! the public TOON format specification.
//!
//! * objects are `key: value` lines, nesting by indentation;
//! * arrays of primitives are inline: `tags[3]: a,b,c`;
//! * arrays of objects that share one set of primitive fields are tables:
//!   `items[2]{id,name}:` followed by one delimited row per element;
//! * any other array is a list of `- ` items;
//! * strings are quoted only when they would otherwise read as something else.
//!
//! [`encode`] and [`decode`] round-trip every JSON value (numbers compare by
//! value: `1.0` comes back as `1`).

use serde_json::{Map, Number, Value};

/// Encoder settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Opts {
    /// Spaces per nesting level.
    pub indent: usize,
    /// Separator for inline arrays and table rows: `,`, `|` or tab.
    pub delimiter: char,
    /// Widest table row or inline array line, in characters, before the
    /// array falls back to one `- ` item per line.
    pub max_row: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            indent: 2,
            delimiter: ',',
            max_row: 200,
        }
    }
}

/// The notation, explained once for the model (tool specs refer to it and do
/// not repeat it). Byte-stable: it never changes between turns.
pub const LEGEND: &str = "Tool results use TOON, a compact form of JSON. `key: value` is a field and \
indentation nests. `name[N]: a,b,c` is a list of N values. `name[N]{f1,f2}:` is a table: each \
following line is one row, values in field order. `- ` starts a list item. Strings are quoted \
only when they contain a delimiter, colon, quote or bracket, have edge spaces, or would read \
as a number, boolean or null.";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("toon line {line}: {msg}")]
pub struct ToonError {
    /// 1-based line in the input (0 for a whole-document problem).
    pub line: usize,
    pub msg: String,
}

fn err<T>(line: usize, msg: impl Into<String>) -> Result<T, ToonError> {
    Err(ToonError {
        line,
        msg: msg.into(),
    })
}

/// Estimated tokens in `s`: ceil(chars / 3.5), the same heuristic the
/// context ledger plans with.
pub fn token_estimate(s: &str) -> u32 {
    let chars = s.chars().count() as u64;
    u32::try_from((2 * chars).div_ceil(7)).unwrap_or(u32::MAX)
}

/// Encodes with the default options.
pub fn to_toon(v: &Value) -> String {
    encode(v, Opts::default())
}

/// Encodes a JSON value as TOON. The output has no trailing newline.
pub fn encode(v: &Value, opts: Opts) -> String {
    let mut e = Enc {
        o: opts,
        lines: Vec::new(),
    };
    match v {
        Value::Object(m) => e.fields(m, 0),
        Value::Array(a) => e.array(0, "", a),
        p => e.lines.push(e.prim(p, None)),
    }
    e.lines.join("\n")
}

// ---------------------------------------------------------------- quoting

fn is_bare_key(k: &str) -> bool {
    let mut cs = k.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// JSON number grammar: -?(0|[1-9]d*)(.d+)?([eE][+-]?d+)?
fn is_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - s
    };
    let int_start = i;
    let n = digits(&mut i);
    if n == 0 || (n > 1 && b[int_start] == b'0') {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// Strings a reader could take for a number: the JSON grammar plus
/// leading-zero forms such as `007`.
fn numberish(s: &str) -> bool {
    if is_number(s) {
        return true;
    }
    let t = s.strip_prefix('-').unwrap_or(s);
    t.len() > 1 && t.starts_with('0') && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn needs_quote(s: &str, delim: Option<char>) -> bool {
    s.is_empty()
        || s.starts_with(char::is_whitespace)
        || s.ends_with(char::is_whitespace)
        || matches!(s, "true" | "false" | "null")
        || numberish(s)
        || s.starts_with('-')
        || s.chars().any(|c| {
            matches!(c, ':' | '"' | '\\' | '[' | ']' | '{' | '}')
                || c.is_control()
                || Some(c) == delim
        })
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn string(s: &str, delim: Option<char>) -> String {
    if needs_quote(s, delim) {
        quote(s)
    } else {
        s.to_string()
    }
}

fn key(k: &str) -> String {
    if is_bare_key(k) {
        k.to_string()
    } else {
        quote(k)
    }
}

fn number(n: &Number) -> String {
    if n.is_i64() || n.is_u64() {
        return n.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    if f == 0.0 {
        // No negative zero.
        return "0".to_string();
    }
    // Display prints the shortest round-trip digits and never an exponent.
    format!("{f}")
}

fn is_prim(v: &Value) -> bool {
    !matches!(v, Value::Array(_) | Value::Object(_))
}

// ---------------------------------------------------------------- encoder

struct Enc {
    o: Opts,
    lines: Vec<String>,
}

impl Enc {
    fn pad(&self, depth: usize) -> String {
        " ".repeat(depth * self.o.indent)
    }

    fn prim(&self, v: &Value, delim: Option<char>) -> String {
        match v {
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => number(n),
            Value::String(s) => string(s, delim),
            _ => unreachable!("not a primitive"),
        }
    }

    fn delim_mark(&self) -> &'static str {
        match self.o.delimiter {
            '\t' => "\t",
            '|' => "|",
            _ => "",
        }
    }

    fn fields(&mut self, m: &Map<String, Value>, depth: usize) {
        for (k, v) in m {
            self.field(depth, &key(k), v);
        }
    }

    fn field(&mut self, depth: usize, k: &str, v: &Value) {
        match v {
            Value::Object(m) => {
                self.lines.push(format!("{}{k}:", self.pad(depth)));
                self.fields(m, depth + 1);
            }
            Value::Array(a) => self.array(depth, k, a),
            p => {
                let p = self.prim(p, None);
                self.lines.push(format!("{}{k}: {p}", self.pad(depth)));
            }
        }
    }

    /// Field names when `a` is a table: non-empty, every element an object
    /// with the same non-empty key set, every value a primitive.
    fn table_fields(a: &[Value]) -> Option<Vec<&String>> {
        let Some(Value::Object(first)) = a.first() else {
            return None;
        };
        if first.is_empty() {
            return None;
        }
        let keys: Vec<&String> = first.keys().collect();
        for v in a {
            let Value::Object(m) = v else { return None };
            if m.len() != keys.len() || !keys.iter().all(|k| m.get(*k).is_some_and(is_prim)) {
                return None;
            }
        }
        Some(keys)
    }

    fn array(&mut self, depth: usize, k: &str, a: &[Value]) {
        let pad = self.pad(depth);
        let n = a.len();
        let dm = self.delim_mark();
        let d = self.o.delimiter;
        if n == 0 {
            self.lines.push(format!("{pad}{k}[0{dm}]:"));
            return;
        }
        if a.iter().all(is_prim) {
            let vals: Vec<String> = a.iter().map(|v| self.prim(v, Some(d))).collect();
            let line = format!("{pad}{k}[{n}{dm}]: {}", vals.join(&d.to_string()));
            if line.chars().count() <= self.o.max_row {
                self.lines.push(line);
                return;
            }
        } else if let Some(keys) = Self::table_fields(a) {
            let row_pad = self.pad(depth + 1);
            let rows: Vec<String> = a
                .iter()
                .map(|v| {
                    let m = v.as_object().expect("table element");
                    let cells: Vec<String> =
                        keys.iter().map(|k| self.prim(&m[*k], Some(d))).collect();
                    format!("{row_pad}{}", cells.join(&d.to_string()))
                })
                .collect();
            if rows.iter().all(|r| r.chars().count() <= self.o.max_row) {
                let head: Vec<String> = keys
                    .iter()
                    .map(|k| {
                        if is_bare_key(k) {
                            k.to_string()
                        } else {
                            quote(k)
                        }
                    })
                    .collect();
                self.lines.push(format!(
                    "{pad}{k}[{n}{dm}]{{{}}}:",
                    head.join(&d.to_string())
                ));
                self.lines.extend(rows);
                return;
            }
        }
        // List form: one `- ` item per element.
        self.lines.push(format!("{pad}{k}[{n}{dm}]:"));
        for v in a {
            self.item(depth + 1, v);
        }
    }

    /// One list item with its hyphen at `depth`. Its content is laid out as
    /// if at `depth + 1`, with the first line's indent replaced by `- `.
    fn item(&mut self, depth: usize, v: &Value) {
        let pad = self.pad(depth);
        let start = self.lines.len();
        match v {
            Value::Object(m) if m.is_empty() => {
                self.lines.push(format!("{pad}-"));
                return;
            }
            Value::Object(m) => self.fields(m, depth + 1),
            Value::Array(a) => self.array(depth + 1, "", a),
            p => {
                let p = self.prim(p, Some(self.o.delimiter));
                self.lines.push(format!("{pad}- {p}"));
                return;
            }
        }
        let inner = self.pad(depth + 1);
        let first = &self.lines[start];
        let rest = first.strip_prefix(&inner).unwrap_or(first).to_string();
        self.lines[start] = format!("{pad}- {rest}");
    }
}

// ---------------------------------------------------------------- decoder

#[derive(Debug, Clone)]
struct Line<'a> {
    depth: usize,
    text: &'a str,
    no: usize,
}

/// Decodes TOON written with a 2-space indent.
pub fn decode(s: &str) -> Result<Value, ToonError> {
    decode_with(s, 2)
}

/// Decodes TOON written with `indent` spaces per level.
pub fn decode_with(s: &str, indent: usize) -> Result<Value, ToonError> {
    let indent = indent.max(1);
    let mut lines = Vec::new();
    for (i, raw) in s.split('\n').enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.trim().is_empty() {
            continue;
        }
        let text = raw.trim_start_matches(' ');
        let spaces = raw.len() - text.len();
        if text.starts_with('\t') {
            return err(i + 1, "tab in indentation");
        }
        if spaces % indent != 0 {
            return err(
                i + 1,
                format!("indent {spaces} is not a multiple of {indent}"),
            );
        }
        lines.push(Line {
            depth: spaces / indent,
            text,
            no: i + 1,
        });
    }
    let mut p = Parser { lines, pos: 0 };
    let Some(first) = p.lines.first().cloned() else {
        return Ok(Value::Object(Map::new()));
    };
    if first.depth != 0 {
        return err(first.no, "document starts indented");
    }
    let v = if first.text.starts_with('[') {
        p.pos = 1;
        let h = header(first.text, first.no)?;
        if h.key.is_some() {
            return err(first.no, "expected a root array");
        }
        p.array_body(&h, 0, first.no)?
    } else if split_key(first.text).is_some() {
        p.object(0, None)?
    } else {
        p.pos = 1;
        prim_token(first.text, first.no)?
    };
    if let Some(l) = p.lines.get(p.pos) {
        return err(l.no, "unexpected content");
    }
    Ok(v)
}

/// A parsed `key[N]{fields}: rest` or `key: rest` line.
#[derive(Debug)]
struct Header<'a> {
    key: Option<String>,
    /// Present for arrays.
    len: Option<usize>,
    delim: char,
    fields: Option<Vec<String>>,
    rest: &'a str,
}

/// Byte index of the first `:` outside quotes, if any.
fn unquoted_colon(s: &str) -> Option<usize> {
    let mut in_q = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if in_q {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_q = false;
            }
        } else if c == '"' {
            in_q = true;
        } else if c == ':' {
            return Some(i);
        }
    }
    None
}

/// `(key part, after colon)` when the line is a field or array header.
fn split_key(s: &str) -> Option<(&str, &str)> {
    let i = unquoted_colon(s)?;
    let (k, rest) = (&s[..i], &s[i + 1..]);
    if rest.is_empty() || rest.starts_with(' ') {
        Some((k, rest))
    } else {
        None
    }
}

/// Reads a quoted string at the start of `s`; returns it and the rest.
fn read_quoted(s: &str, no: usize) -> Result<(String, &str), ToonError> {
    let mut out = String::new();
    let mut it = s.char_indices();
    if !matches!(it.next(), Some((_, '"'))) {
        return err(no, "expected a quote");
    }
    while let Some((i, c)) = it.next() {
        match c {
            '"' => return Ok((out, &s[i + 1..])),
            '\\' => match it.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'u')) => {
                    let hex: String = (0..4).filter_map(|_| it.next().map(|(_, c)| c)).collect();
                    let c = u32::from_str_radix(&hex, 16)
                        .ok()
                        .filter(|_| hex.len() == 4)
                        .and_then(char::from_u32);
                    match c {
                        Some(c) => out.push(c),
                        None => return err(no, "bad \\u escape"),
                    }
                }
                _ => return err(no, "bad escape"),
            },
            c => out.push(c),
        }
    }
    err(no, "unterminated string")
}

fn header(s: &str, no: usize) -> Result<Header<'_>, ToonError> {
    let Some((kpart, rest)) = split_key(s) else {
        return err(no, "expected `key:`");
    };
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    let (key, tail) = if kpart.starts_with('"') {
        let (k, t) = read_quoted(kpart, no)?;
        (Some(k), t)
    } else {
        let end = kpart.find('[').unwrap_or(kpart.len());
        let k = &kpart[..end];
        (
            if k.is_empty() {
                None
            } else {
                Some(k.to_string())
            },
            &kpart[end..],
        )
    };
    if tail.is_empty() {
        if key.is_none() {
            return err(no, "empty key");
        }
        return Ok(Header {
            key,
            len: None,
            delim: ',',
            fields: None,
            rest,
        });
    }
    let Some(inner) = tail.strip_prefix('[') else {
        return err(no, "bad key");
    };
    let Some(close) = inner.find(']') else {
        return err(no, "unclosed [");
    };
    let spec = &inner[..close];
    let (digits, delim) = match spec.chars().last() {
        Some('|') => (&spec[..spec.len() - 1], '|'),
        Some('\t') => (&spec[..spec.len() - 1], '\t'),
        _ => (spec, ','),
    };
    let len: usize = match digits.parse() {
        Ok(n) if digits.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => return err(no, format!("bad length `{digits}`")),
    };
    let after = &inner[close + 1..];
    let fields = if let Some(f) = after.strip_prefix('{') {
        let Some(body) = f.strip_suffix('}') else {
            return err(no, "bad field list");
        };
        let mut names = Vec::new();
        for tok in split_delim(body, delim) {
            let name = if tok.starts_with('"') {
                let (k, t) = read_quoted(tok, no)?;
                if !t.is_empty() {
                    return err(no, "bad field name");
                }
                k
            } else if tok.is_empty() {
                return err(no, "empty field name");
            } else {
                tok.to_string()
            };
            names.push(name);
        }
        Some(names)
    } else if after.is_empty() {
        None
    } else {
        return err(no, "bad array header");
    };
    Ok(Header {
        key,
        len: Some(len),
        delim,
        fields,
        rest,
    })
}

/// Splits on `delim` outside quotes.
fn split_delim(s: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_q = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if in_q {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_q = false;
            }
        } else if c == '"' {
            in_q = true;
        } else if c == delim {
            out.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    out.push(&s[start..]);
    out
}

fn prim_token(t: &str, no: usize) -> Result<Value, ToonError> {
    if t.starts_with('"') {
        let (s, rest) = read_quoted(t, no)?;
        if !rest.is_empty() {
            return err(no, "text after a quoted string");
        }
        return Ok(Value::String(s));
    }
    Ok(match t {
        "null" => Value::Null,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        t if is_number(t) => parse_number(t),
        t => Value::String(t.to_string()),
    })
}

fn parse_number(t: &str) -> Value {
    let integral = !t.contains(['.', 'e', 'E']);
    if integral {
        if let Ok(i) = t.parse::<i64>() {
            return Value::Number(i.into());
        }
        if let Ok(u) = t.parse::<u64>() {
            return Value::Number(u.into());
        }
    }
    let f: f64 = t.parse().unwrap_or(0.0);
    Number::from_f64(f).map_or(Value::Null, Value::Number)
}

fn row(s: &str, delim: char, no: usize) -> Result<Vec<Value>, ToonError> {
    split_delim(s, delim)
        .into_iter()
        .map(|t| prim_token(t, no))
        .collect()
}

/// Deepest nesting the decoder accepts; deeper input is refused rather than
/// risking the stack.
pub const MAX_DEPTH: usize = 256;

fn check_depth(depth: usize, no: usize) -> Result<(), ToonError> {
    if depth > MAX_DEPTH {
        return err(no, format!("too deep: nesting past {MAX_DEPTH} levels"));
    }
    Ok(())
}

struct Parser<'a> {
    lines: Vec<Line<'a>>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Line<'a>> {
        self.lines.get(self.pos)
    }

    /// Fields at `depth`. `first` is a virtual first line (the content of a
    /// list item's hyphen line).
    fn object(&mut self, depth: usize, first: Option<Line<'a>>) -> Result<Value, ToonError> {
        let no = first.as_ref().or_else(|| self.peek()).map_or(0, |l| l.no);
        check_depth(depth, no)?;
        let mut m = Map::new();
        let mut pending = first;
        loop {
            let line = match pending.take() {
                Some(l) => l,
                None => match self.peek() {
                    Some(l) if l.depth == depth => {
                        let l = l.clone();
                        self.pos += 1;
                        l
                    }
                    Some(l) if l.depth > depth => return err(l.no, "unexpected indent"),
                    _ => break,
                },
            };
            let h = header(line.text, line.no)?;
            let Some(k) = h.key.clone() else {
                return err(line.no, "missing key");
            };
            let v = if h.len.is_some() {
                self.array_body(&h, depth, line.no)?
            } else if h.rest.is_empty() {
                self.object(depth + 1, None)?
            } else {
                prim_token(h.rest, line.no)?
            };
            m.insert(k, v);
        }
        Ok(Value::Object(m))
    }

    /// The elements of an array whose header sits at `depth`.
    fn array_body(&mut self, h: &Header<'_>, depth: usize, no: usize) -> Result<Value, ToonError> {
        check_depth(depth, no)?;
        let n = h.len.unwrap_or(0);
        // The header's count is untrusted: never reserve more than the lines left.
        let room = n.min(self.lines.len().saturating_sub(self.pos));
        if let Some(fields) = &h.fields {
            let mut out = Vec::with_capacity(room);
            for _ in 0..n {
                let Some(l) = self.peek().filter(|l| l.depth == depth + 1).cloned() else {
                    return err(no, format!("table declares {n} rows, found {}", out.len()));
                };
                self.pos += 1;
                let cells = row(l.text, h.delim, l.no)?;
                if cells.len() != fields.len() {
                    return err(
                        l.no,
                        format!("{} cells for {} fields", cells.len(), fields.len()),
                    );
                }
                let m: Map<String, Value> = fields.iter().cloned().zip(cells).collect();
                out.push(Value::Object(m));
            }
            return Ok(Value::Array(out));
        }
        if !h.rest.is_empty() {
            let vals = row(h.rest, h.delim, no)?;
            if vals.len() != n {
                return err(no, format!("declares {n} values, found {}", vals.len()));
            }
            return Ok(Value::Array(vals));
        }
        let mut out = Vec::with_capacity(room);
        for _ in 0..n {
            let Some(l) = self.peek().filter(|l| l.depth == depth + 1).cloned() else {
                return err(no, format!("list declares {n} items, found {}", out.len()));
            };
            self.pos += 1;
            out.push(self.item(&l)?);
        }
        Ok(Value::Array(out))
    }

    fn item(&mut self, l: &Line<'a>) -> Result<Value, ToonError> {
        if l.text == "-" {
            return Ok(Value::Object(Map::new()));
        }
        let Some(content) = l.text.strip_prefix("- ") else {
            return err(l.no, "expected a `- ` list item");
        };
        let virt = Line {
            depth: l.depth + 1,
            text: content,
            no: l.no,
        };
        if content.starts_with('[') {
            let h = header(content, l.no)?;
            if h.key.is_some() {
                return err(l.no, "bad array item");
            }
            return self.array_body(&h, l.depth + 1, l.no);
        }
        if split_key(content).is_some() {
            return self.object(l.depth + 1, Some(virt));
        }
        prim_token(content, l.no)
    }
}

// ---------------------------------------------------------------- one-line objects

/// A flat object on one line: `k: v, k: v`. Values are quoted as table
/// cells are (so a comma or colon inside a value is quoted). Used for
/// headers and summaries that sit beside plain text.
pub fn inline(pairs: &[(&str, Value)]) -> String {
    let enc = Enc {
        o: Opts::default(),
        lines: Vec::new(),
    };
    pairs
        .iter()
        .map(|(k, v)| {
            let v = if is_prim(v) {
                enc.prim(v, Some(','))
            } else {
                quote(&v.to_string())
            };
            format!("{}: {v}", key(k))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Reads a line written by [`inline`] back into its pairs, in order.
pub fn decode_inline(s: &str) -> Result<Vec<(String, Value)>, ToonError> {
    let mut out = Vec::new();
    for part in split_delim(s.trim_end_matches(['\n', '\r']), ',') {
        let part = part.strip_prefix(' ').unwrap_or(part);
        let h = header(part, 1)?;
        let (Some(k), None) = (h.key, h.len) else {
            return err(1, format!("bad pair `{part}`"));
        };
        out.push((k, prim_token(h.rest, 1)?));
    }
    Ok(out)
}

/// The byte-stable stub that replaces a demoted tool result:
/// `stub: read, target: src/lib.rs, tokens: 1200, spilled: .govrun/spill/k.txt`.
/// No timestamps, so the same demotion always yields the same bytes.
pub fn stub(tool: &str, target: &str, tokens: u32, spilled: Option<&str>) -> String {
    let mut pairs = vec![
        ("stub", Value::from(tool)),
        ("target", Value::from(target)),
        ("tokens", Value::from(tokens)),
    ];
    if let Some(p) = spilled {
        pairs.push(("spilled", Value::from(p)));
    }
    inline(&pairs)
}

/// Encoded width of one table row made of `cells` (no indent).
pub fn row_width(cells: &[&Value], opts: &Opts) -> usize {
    let enc = Enc {
        o: *opts,
        lines: Vec::new(),
    };
    let body: Vec<String> = cells
        .iter()
        .map(|v| {
            if is_prim(v) {
                enc.prim(v, Some(opts.delimiter))
            } else {
                v.to_string()
            }
        })
        .collect();
    body.join(&opts.delimiter.to_string()).chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_and_quoting() {
        assert!(is_number("-12.5e3"));
        assert!(!is_number("05"));
        assert!(numberish("05"));
        assert!(needs_quote("true", None));
        assert!(needs_quote("a,b", Some(',')));
        assert!(!needs_quote("a,b", None));
        assert!(!needs_quote("src/lib.rs", Some(',')));
    }

    #[test]
    fn table_shape() {
        let v = json!({"items": [{"a": 1, "b": "x"}, {"a": 2, "b": "y z"}]});
        assert_eq!(to_toon(&v), "items[2]{a,b}:\n  1,x\n  2,y z");
    }

    #[test]
    fn estimate_matches_ledger_heuristic() {
        assert_eq!(token_estimate("abcdefg"), 2);
        assert_eq!(token_estimate("abcdefgh"), 3);
    }
}
