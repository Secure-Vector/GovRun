//! One palette, one place: outside the theme modules no file
//! in any workspace crate names a colour. The non-test code of every
//! `crates/*/src/**/*.rs` is scanned (comments and `#[cfg(test)] mod`
//! bodies left out) for `Color::Rgb`, `Color::Indexed`, any other
//! `Color::<Variant>`, a `#rrggbb` hex literal, an SGR colour escape
//! (`\x1b[31m`, `\x1b[9xm`, `38;2;`, `38;5;`, `48;…`) and an `(r, g, b)`
//! tuple in a `const` item.

use std::path::{Path, PathBuf};

/// The files that may name colours: the shared roles, the view's
/// tones with their 256-colour indexes, and the two colour-depth
/// conversions (the 16-colour table and the capability pass).
const THEME_FILES: [&str; 6] = [
    "govrun-tui/src/theme.rs",
    "govrun-tui/src/ansi16.rs",
    "govrun-tui/src/caps.rs",
    "govrun-view/src/theme.rs",
    // The mascot's own palette (body greys, visor, eyes, state tints) and
    // its escape writer: govrun-mascot sits under govrun-tui and cannot
    // read the theme. On the light theme the screens draw it in the text
    // tone (`govrun_tui::theme::mascot_colour`).
    "govrun-mascot/src/lib.rs",
    // The app icon, drawn from the same mascot palette.
    "govrun-mascot/src/icon.rs",
];

/// `src` without comments and without the bodies of `#[cfg(test)] mod
/// <name> { .. }`, string contents kept; newlines kept so line numbers
/// hold.
fn live_code(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let starts = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c));
    let mut i = 0;
    let mut depth = 0usize;
    let mut test_mod: Option<usize> = None;
    let mut pending_test = false;
    // Pushes `c` when outside a test body (newlines always).
    let keep = |out: &mut String, c: char, in_test: bool| {
        if c == '\n' {
            out.push('\n');
        } else if !in_test {
            out.push(c);
        }
    };
    while i < b.len() {
        let c = b[i];
        let in_test = test_mod.is_some();
        if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else if starts(i, "#[cfg(test)]") {
            pending_test = true;
            i += "#[cfg(test)]".len();
        } else if c == '{' {
            if pending_test && test_mod.is_none() {
                let head: String = b[i.saturating_sub(120)..i].iter().collect();
                let tail = head.rsplit("#[cfg(test)]").next().unwrap_or("");
                if tail.split_whitespace().next() == Some("mod") {
                    test_mod = Some(depth);
                }
            }
            pending_test = false;
            keep(&mut out, c, in_test);
            depth += 1;
            i += 1;
        } else if c == '}' {
            depth = depth.saturating_sub(1);
            keep(&mut out, c, in_test);
            if test_mod == Some(depth) {
                test_mod = None;
            }
            i += 1;
        } else if c == ';' {
            pending_test = false;
            keep(&mut out, c, in_test);
            i += 1;
        } else if c == 'r'
            && (i == 0 || !ident(b[i - 1]) || b[i - 1] == 'b')
            && matches!(b.get(i + 1), Some('"') | Some('#'))
        {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&'"') {
                keep(&mut out, c, in_test);
                i += 1;
                continue;
            }
            j += 1;
            while j < b.len() {
                if b[j] == '"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&'#')) {
                    break;
                }
                keep(&mut out, b[j], in_test);
                j += 1;
            }
            i = j + 1 + hashes;
        } else if c == '"' {
            keep(&mut out, c, in_test);
            let mut j = i + 1;
            while j < b.len() && b[j] != '"' {
                if b[j] == '\\' {
                    keep(&mut out, b[j], in_test);
                    j += 1;
                }
                if j < b.len() {
                    keep(&mut out, b[j], in_test);
                }
                j += 1;
            }
            keep(&mut out, '"', in_test);
            i = j + 1;
        } else if c == '\'' {
            // A char literal (`'{'`, `'\''`) is skipped whole; a lifetime
            // is one quote.
            if b.get(i + 1) == Some(&'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != '\'' {
                    j += 1;
                }
                i = j + 1;
            } else if b.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                keep(&mut out, c, in_test);
                i += 1;
            }
        } else {
            keep(&mut out, c, in_test);
            i += 1;
        }
    }
    out
}

/// What names a colour on `line`: `Color::<Variant>` or `#rrggbb`.
fn colour_names(line: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut from = 0;
    while let Some(at) = line[from..].find("Color::") {
        let at = from + at;
        let rest = &line[at + "Color::".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let before = line[..at].chars().next_back();
        let own = !before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if own && name.starts_with(|c: char| c.is_ascii_uppercase()) {
            hits.push(format!("Color::{name}"));
        }
        from = at + "Color::".len();
    }
    hits.extend(sgr_colours(line));
    if let Some(t) = const_rgb(line) {
        hits.push(t);
    }
    let b = line.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'#'
            && b.len() >= i + 7
            && b[i + 1..i + 7].iter().all(u8::is_ascii_hexdigit)
            && !b.get(i + 7).is_some_and(u8::is_ascii_alphanumeric)
        {
            hits.push(line[i..i + 7].to_string());
        }
    }
    hits
}

/// SGR escapes on `line` that set a colour: an ESC written `\x1b[` or
/// `\u{1b}[` whose parameters hold 30–38, 40–48, 90–97 or 100–107, and
/// any `38;2;`, `38;5;`, `48;2;`, `48;5;` run.
fn sgr_colours(line: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for esc in ["\\x1b[", "\\u{1b}["] {
        let mut from = 0;
        while let Some(at) = line[from..].find(esc) {
            let start = from + at + esc.len();
            let params: String = line[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == ';')
                .collect();
            let colour = params
                .split(';')
                .filter_map(|p| p.parse::<u16>().ok())
                .any(|n| {
                    (30..=38).contains(&n)
                        || (40..=48).contains(&n)
                        || (90..=97).contains(&n)
                        || (100..=107).contains(&n)
                });
            if colour {
                hits.push(format!("{esc}{params}"));
            }
            from = start;
        }
    }
    for run in ["38;2;", "38;5;", "48;2;", "48;5;"] {
        if line.contains(run) && !hits.iter().any(|h| h.contains(run)) {
            hits.push(run.to_string());
        }
    }
    hits
}

/// An `(r, g, b)` tuple of three integer literals in a `const` item.
fn const_rgb(line: &str) -> Option<String> {
    let t = line.trim_start();
    let item = t
        .strip_prefix("pub(crate) ")
        .or_else(|| t.strip_prefix("pub "))
        .unwrap_or(t);
    let rest = item.strip_prefix("const ")?;
    let value = rest.split_once('=')?.1.trim();
    let inner = value.strip_prefix('(')?.split_once(')')?.0;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let int = |p: &str| {
        let p = p.strip_prefix("0x").unwrap_or(p);
        !p.is_empty() && p.chars().all(|c| c.is_ascii_hexdigit() || c == '_')
    };
    (parts.len() == 3 && parts.iter().all(|p| int(p))).then(|| format!("({inner})"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn the_scanner_reads_what_it_should() {
    let src = "let a = Color::Rgb(1, 2, 3); // Color::Red\n\
               /* Color::Blue */ let s = \"#a1b2c3\";\n\
               let q = '{';\n\
               #[cfg(test)]\nmod tests {\n    let t = Color::Green;\n}\n\
               let after = Color::Indexed(4);\n";
    let code = live_code(src);
    let hits: Vec<String> = code.lines().flat_map(colour_names).collect();
    assert_eq!(hits, ["Color::Rgb", "#a1b2c3", "Color::Indexed"]);
    // Escapes and tuples.
    assert_eq!(
        colour_names(r#"const RED: &str = "\x1b[31m";"#),
        ["\\x1b[31"]
    );
    assert_eq!(colour_names(r#"let b = "\x1b[1;91m";"#), ["\\x1b[1;91"]);
    assert_eq!(
        colour_names(r#"format!("\u{1b}[38;2;{r};{g};{b}m")"#).len(),
        1
    );
    assert!(colour_names(r#"const RESET: &str = "\x1b[0m";"#).is_empty());
    assert!(colour_names(r#"const BOLD: &str = "\x1b[1m";"#).is_empty());
    assert!(colour_names(r#"let up = "\x1b[2A";"#).is_empty());
    assert_eq!(
        colour_names("pub(crate) const X: Rgb = (0xb4, 0xc0, 0xcc);"),
        ["(0xb4, 0xc0, 0xcc)"]
    );
    assert!(colour_names("const SIZE: (u16, u16) = (80, 24);").is_empty());
    assert!(colour_names("let t = (1, 2, 3);").is_empty());
    assert!(colour_names("TermColor::Rgb").is_empty());
    assert!(colour_names("\"#abcdefg\"").is_empty());
    assert_eq!(code.lines().count(), src.lines().count());
}

#[test]
fn no_file_outside_the_theme_modules_names_a_colour() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .to_path_buf();
    let mut files = Vec::new();
    let Ok(rd) = std::fs::read_dir(&crates) else {
        panic!("no crates dir at {}", crates.display());
    };
    for e in rd.flatten() {
        rust_files(&e.path().join("src"), &mut files);
    }
    assert!(files.len() > 20, "scanned too few files: {}", files.len());
    let mut found = Vec::new();
    for f in &files {
        let rel = f
            .strip_prefix(&crates)
            .unwrap_or(f)
            .to_string_lossy()
            .replace('\\', "/");
        if THEME_FILES.contains(&rel.as_str()) {
            continue;
        }
        let src = std::fs::read_to_string(f).unwrap_or_default();
        for (n, line) in live_code(&src).lines().enumerate() {
            for hit in colour_names(line) {
                found.push(format!("{rel}:{}: {hit}", n + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "colours named outside the theme modules (move them to govrun-tui/src/theme.rs):\n{}",
        found.join("\n")
    );
}
