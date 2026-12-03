//! One brand, one source: no string literal outside
//! `govrun-tui/src/brand.rs` names the product or the company (in any
//! casing but the lowercase id `govrun`), says `harness by`, or carries a
//! `v0.` version, in the non-test code of any workspace crate or in the
//! text assets the crates embed (`crates/*/assets`).

use std::path::{Path, PathBuf};

/// What no literal outside brand.rs may contain, matched ignoring case.
const BRAND_WORDS: [&str; 4] = ["govrun", "securevector", "harness by", "v0."];

/// Literals outside this task's crates that are prose about the product's
/// own files, not brand display (the safety floor's reasons and one error
/// message). Each is `(path under crates/, the literal's text)`.
const PROSE: [(&str, &str); 6] = [
    // The conduct line tells the model it is not the harness.
    (
        "govrun-floor/src/lib.rs",
        "You are the model running inside GovRun, the harness; GovRun is not you. If asked who you are, name your model.\nReply in plain text without emoji.",
    ),
    // A comment line in an embedded TOML asset, never shown.
    (
        "govrun-provider/assets/catalog.toml",
        "# GovRun model catalog (native harness).",
    ),
    (
        "govrun-floor/src/bash.rs",
        "changes GovRun's environment ({name})",
    ),
    (
        "govrun-floor/src/bash.rs",
        "writes a path that names GovRun's own folder",
    ),
    (
        "govrun-core/src/error.rs",
        "not connected to the SecureVector app",
    ),
    // The address of the published price file: a URL, never shown as copy.
    (
        "govrun-provider/src/prices.rs",
        "https://raw.githubusercontent.com/Secure-Vector/GovRun/master/prices/prices.json",
    ),
];

/// The brand words `text` carries. The lowercase ids `govrun` and
/// `securevector` (config keys, flags, file names, plugin ids, the
/// package) and the `GOVRUN_`/`SECUREVECTOR_` env prefixes are allowed;
/// any other casing (`GovRun`, `GOVRUN`, `Govrun`) is a brand word.
fn brand_hits(text: &str) -> Vec<&'static str> {
    let lower = text.to_lowercase();
    let mut hits = Vec::new();
    for w in BRAND_WORDS {
        let mut from = 0;
        while let Some(at) = lower[from..].find(w) {
            let at = from + at;
            let orig = text.get(at..at + w.len()).unwrap_or("");
            let id = matches!(w, "govrun" | "securevector");
            let env = orig == w.to_uppercase() && text[at + w.len()..].starts_with('_');
            if !(id && (orig == w || env)) {
                hits.push(w);
                break;
            }
            from = at + w.len();
        }
    }
    hits
}

/// True when a literal's text holds escapes a plain scan cannot read
/// (`\u{..}`, `\x..`): it is reported as unscannable, not failed.
fn unscannable(text: &str) -> bool {
    text.contains("\\u{") || text.contains("\\x")
}

/// A string literal: the line it starts on and its text as written.
#[derive(Debug, PartialEq)]
struct Lit {
    line: usize,
    text: String,
}

/// The string literals in `src` (plain, raw and byte strings), skipping
/// comments, char literals and the bodies of `#[cfg(test)] mod <name> {
/// .. }` (matched by braces, at any depth). `concat!(` in code is noted in
/// `macros` (its pieces are still scanned, the joined text is not).
fn literals(src: &str, macros: &mut Vec<usize>) -> Vec<Lit> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let starts = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c));
    let mut depth = 0usize;
    // The depth a test module's body opened at, while inside one.
    let mut test_mod: Option<usize> = None;
    let mut pending_test = false;
    while i < b.len() {
        let c = b[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                if b[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
        } else if starts(i, "#[cfg(test)]") {
            pending_test = true;
            i += "#[cfg(test)]".len();
        } else if starts(i, "concat!(") && (i == 0 || !ident(b[i - 1])) {
            if test_mod.is_none() {
                macros.push(line);
            }
            i += "concat!(".len();
        } else if c == '{' {
            if pending_test && test_mod.is_none() {
                // `#[cfg(test)]` then `mod <name> {`: only then a test body.
                let head: String = b[..i].iter().rev().take(80).collect::<String>();
                let head: String = head.chars().rev().collect();
                let tail = head.rsplit("#[cfg(test)]").next().unwrap_or("");
                if tail.split_whitespace().next() == Some("mod") {
                    test_mod = Some(depth);
                }
            }
            pending_test = false;
            depth += 1;
            i += 1;
        } else if c == '}' {
            depth = depth.saturating_sub(1);
            if test_mod == Some(depth) {
                test_mod = None;
            }
            i += 1;
        } else if c == ';' {
            // `#[cfg(test)] mod x;` or an attributed item: no body here.
            pending_test = false;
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
                i += 1;
                continue;
            }
            let start_line = line;
            j += 1;
            let mut text = String::new();
            while j < b.len() {
                if b[j] == '"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&'#')) {
                    break;
                }
                if b[j] == '\n' {
                    line += 1;
                }
                text.push(b[j]);
                j += 1;
            }
            if test_mod.is_none() {
                out.push(Lit {
                    line: start_line,
                    text,
                });
            }
            i = j + 1 + hashes;
        } else if c == '"' {
            let start_line = line;
            let mut j = i + 1;
            let mut text = String::new();
            while j < b.len() && b[j] != '"' {
                if b[j] == '\\' {
                    text.push(b[j]);
                    j += 1;
                }
                if j < b.len() {
                    if b[j] == '\n' {
                        line += 1;
                    }
                    text.push(b[j]);
                }
                j += 1;
            }
            if test_mod.is_none() {
                out.push(Lit {
                    line: start_line,
                    text,
                });
            }
            i = j + 1;
        } else if c == '\'' {
            if b.get(i + 1) == Some(&'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != '\'' {
                    j += 1;
                }
                i = j + 1;
            } else if b.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Every `.rs` file under `dir` outside `tests`, `benches`, `examples`
/// and `target` folders, and every file under an `assets` folder.
fn files(dir: &Path, rust: &mut Vec<PathBuf>, assets: &mut Vec<PathBuf>, in_assets: bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_dir() {
            if !matches!(name.as_str(), "tests" | "benches" | "examples" | "target") {
                files(&p, rust, assets, in_assets || name == "assets");
            }
        } else if in_assets {
            assets.push(p);
        } else if name.ends_with(".rs") {
            rust.push(p);
        }
    }
}

#[test]
fn no_brand_literal_lives_outside_brand_rs() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (mut rust, mut assets) = (Vec::new(), Vec::new());
    files(&crates, &mut rust, &mut assets, false);
    assert!(rust.len() > 50, "found the workspace: {}", rust.len());
    let rel = |f: &Path| {
        f.strip_prefix(&crates)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut found = Vec::new();
    for f in &rust {
        let rel = rel(f);
        if rel == "govrun-tui/src/brand.rs" {
            continue;
        }
        let src = std::fs::read_to_string(f).unwrap();
        let mut macros = Vec::new();
        for lit in literals(&src, &mut macros) {
            if brand_hits(&lit.text).is_empty() {
                if unscannable(&lit.text) {
                    eprintln!("unscannable literal (escapes): {rel}:{}", lit.line);
                }
                continue;
            }
            if PROSE.iter().any(|(p, t)| *p == rel && *t == lit.text) {
                continue;
            }
            found.push(format!("{rel}:{}: {:?}", lit.line, lit.text));
        }
        for line in macros {
            eprintln!("unscannable concat!: {rel}:{line}");
        }
    }
    for f in &assets {
        // Binary assets (the Guardian image) have no text to scan.
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        for (n, l) in text.lines().enumerate() {
            if !brand_hits(l).is_empty() && !PROSE.iter().any(|(p, t)| *p == rel(f) && t == &l) {
                found.push(format!("{}:{}: {l:?}", rel(f), n + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "brand literals outside brand.rs:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_scanner_sees_plain_raw_and_multi_line_literals_and_skips_test_modules() {
    let src = "// \"GovRun\" in a comment\nlet a = \"GovRun\";\nlet b = r#\"x\n# GOVRUN\"#;\nlet c = '\"';\nlet d: &'static str = \"v0.1\";\n#[cfg(test)]\nmod test_support;\nfn f() { let e = \"SecureVector\"; }\n#[cfg(test)]\nmod tests {\n    fn g() { if x { \"GovRun\"; } }\n}\nlet z = \"Govrun after\";\n";
    let mut macros = Vec::new();
    let got: Vec<(usize, String)> = literals(src, &mut macros)
        .into_iter()
        .filter(|l| !brand_hits(&l.text).is_empty())
        .map(|l| (l.line, l.text))
        .collect();
    assert_eq!(
        got,
        vec![
            (2, "GovRun".to_string()),
            (3, "x\n# GOVRUN".to_string()),
            (6, "v0.1".to_string()),
            (9, "SecureVector".to_string()),
            (14, "Govrun after".to_string()),
        ]
    );
    assert!(macros.is_empty());
}

#[test]
fn the_lowercase_id_and_env_names_pass_and_other_casings_do_not() {
    assert!(brand_hits("govrun config launcher on").is_empty());
    assert!(brand_hits(".govrun/policy.toml").is_empty());
    assert!(brand_hits("GOVRUN_MASCOT").is_empty());
    assert!(brand_hits("SECUREVECTOR_API_KEY").is_empty());
    assert!(brand_hits("@securevector/opencode-guard").is_empty());
    assert_eq!(brand_hits("Securevector"), ["securevector"]);
    assert_eq!(brand_hits("GOVRUN keys"), ["govrun"]);
    assert_eq!(brand_hits("govrun and GovRun"), ["govrun"]);
    assert_eq!(brand_hits("Harness By"), ["harness by"]);
    assert_eq!(brand_hits("V0.2"), ["v0."]);
}

#[test]
fn concat_and_escaped_literals_are_flagged_unscannable() {
    let mut macros = Vec::new();
    let src = "const A: &str = concat!(\"Gov\", \"Run\");\nconst B: &str = \"Gov\\u{52}un\";\nconst C: &str = \"\\x47ovRun\";\n";
    let lits = literals(src, &mut macros);
    assert_eq!(macros, [1], "concat! is noted");
    assert!(lits.iter().all(|l| brand_hits(&l.text).is_empty()));
    assert!(unscannable(&lits[2].text) && unscannable(&lits[3].text));
    assert!(!unscannable("plain text"));
}
