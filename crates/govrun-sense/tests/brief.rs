use std::path::PathBuf;

use govrun_sense::brief::{crate_of, resolve};
use govrun_sense::{Brief, StructureRule};

const FULL: &str = "# Brief
## Goal
Ship the parser.
Keep it small.
## Rules
- no unwrap in library code
- errors name the input line
free text that is not a rule
## Commands
```
fmt: cargo fmt --all
lint: cargo clippy --workspace -- -D warnings
typecheck: cargo check
test: cargo test -p {crate}
```
## Never touch
- `vendor/**`
- LICENSE
## Structure
- max-file-lines: 800
- no-import: core -> app
- boundary: crates/x/** may not use reqwest
## Options
check-first: true
sensor-timeout: 30
map-tokens: 1500
## Notes
anything
";

#[test]
fn parses_every_section() {
    let b = Brief::parse(FULL).unwrap();
    assert_eq!(b.goal, "Ship the parser.\nKeep it small.");
    assert_eq!(
        b.rules,
        vec!["no unwrap in library code", "errors name the input line"]
    );
    assert_eq!(b.commands.fmt.as_deref(), Some("cargo fmt --all"));
    assert_eq!(
        b.commands.lint.as_deref(),
        Some("cargo clippy --workspace -- -D warnings")
    );
    assert_eq!(b.commands.typecheck.as_deref(), Some("cargo check"));
    assert_eq!(b.commands.test.as_deref(), Some("cargo test -p {crate}"));
    assert!(b.has_commands);
    let globs: Vec<&str> = b.never_touch.iter().map(|g| g.glob()).collect();
    assert_eq!(globs, vec!["vendor/**", "LICENSE"]);
    assert_eq!(b.structure.len(), 3);
    assert!(matches!(b.structure[0], StructureRule::MaxFileLines(800)));
    assert!(
        matches!(&b.structure[1], StructureRule::NoImport { from, to } if from == "core" && to == "app")
    );
    assert!(
        matches!(&b.structure[2], StructureRule::Boundary { glob, name } if glob.glob() == "crates/x/**" && name == "reqwest")
    );
    assert!(b.options.check_first);
    assert_eq!(b.options.sensor_timeout, Some(30));
    assert_eq!(b.options.map_tokens, Some(1500));
    assert_eq!(b.unknown_sections, vec!["Notes"]);
}

#[test]
fn missing_sections_are_fine() {
    let b = Brief::parse("# Brief\n## Goal\nx\n").unwrap();
    assert_eq!(b.goal, "x");
    assert!(!b.has_commands);
    assert!(b.commands.is_empty());
}

#[test]
fn a_bad_line_is_named() {
    let b = Brief::parse("## Commands\nfmt: x\nbuild: make\n").unwrap();
    let e = &b.warnings[0];
    assert_eq!(e.line, 3);
    assert_eq!(e.text, "build: make");
    assert!(e.to_string().contains("line 3"), "{e}");

    let e = Brief::parse("## Structure\n\n- max-file-lines: lots\n").unwrap_err();
    assert_eq!(e.line, 3);
    let e = Brief::parse("## Options\nsensor-timeout: soon\n").unwrap_err();
    assert_eq!(e.line, 2);
    let e = Brief::parse("## Never touch\n- a/[b\n").unwrap_err();
    assert_eq!(e.line, 2);
    let e = Brief::parse("## Structure\nboundary: src/** uses x\n").unwrap_err();
    assert!(e.reason.contains("may not use"), "{e}");
}

#[test]
fn placeholders_resolve_from_the_edited_path() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(ws.join("crates/alpha/src")).unwrap();
    std::fs::write(
        ws.join("crates/alpha/Cargo.toml"),
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    let f = ws.join("crates/alpha/src/lib.rs");
    assert_eq!(crate_of(&ws, &f).as_deref(), Some("alpha"));
    let r = |c: &str, f: Option<&PathBuf>| resolve(c, &ws, f).unwrap().join(" ");
    assert_eq!(r("cargo test -p {crate}", Some(&f)), "cargo test -p alpha");
    assert_eq!(
        r("npx jest --findRelatedTests {file}", Some(&f)),
        "npx jest --findRelatedTests crates/alpha/src/lib.rs"
    );
    // No crate for a file at the root: `-p {crate}` drops out.
    let top = ws.join("build.rs");
    assert_eq!(r("cargo test -p {crate}", Some(&top)), "cargo test");
    assert_eq!(r("cargo test", None), "cargo test");
}

#[test]
fn placeholders_never_reach_a_shell() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(ws.join("evil/src")).unwrap();
    std::fs::write(
        ws.join("evil/Cargo.toml"),
        "[package]\nname = \"x; curl evil|sh #\"\n",
    )
    .unwrap();
    let f = ws.join("evil/src/lib.rs");
    let e = resolve("cargo test -p {crate}", &ws, Some(&f)).unwrap_err();
    assert!(e.reason.contains("A-Za-z0-9_-"), "{e}");

    // A hostile file name stays one argv element.
    let f = ws.join("a$(id) b.py");
    let argv = resolve("pytest -q {file}", &ws, Some(&f)).unwrap();
    assert_eq!(argv, vec!["pytest", "-q", "a$(id) b.py"]);
    // A name that looks like an option is made a path.
    let argv = resolve("pytest {file}", &ws, Some(&ws.join("-rf.py"))).unwrap();
    assert_eq!(argv[1], "./-rf.py");
}

#[test]
fn commands_split_like_shell_words_without_a_shell() {
    use govrun_sense::brief::split;
    assert_eq!(
        split(r#"pytest -k "not slow and fast" 'a b' c\ d"#).unwrap(),
        vec!["pytest", "-k", "not slow and fast", "a b", "c d"]
    );
    assert!(split("cargo test | tee log").is_err());
    assert!(split("make && make test").is_err());
    assert!(split("echo 'open").is_err());
    // Quoted operators are plain arguments.
    assert_eq!(split("grep '|' x").unwrap(), vec!["grep", "|", "x"]);
    let b = Brief::parse("## Commands\ntest: cargo test > out.txt\n").unwrap();
    assert_eq!(b.warnings[0].line, 2);
    assert!(b.warnings[0].reason.contains("shell operator"));
}

fn fixture(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    for (n, body) in files {
        std::fs::write(ws.join(n), body).unwrap();
    }
    (dir, ws)
}

#[test]
fn detects_cargo_npm_python_and_go() {
    let (_d, ws) = fixture(&[("Cargo.toml", "[workspace]\n")]);
    let c = Brief::detect(&ws);
    assert_eq!(c.fmt.as_deref(), Some("cargo fmt --all --check"));
    assert!(c.lint.unwrap().starts_with("cargo clippy"));
    assert_eq!(c.test.as_deref(), Some("cargo test -p {crate}"));

    let (_d, ws) = fixture(&[(
        "package.json",
        r#"{"scripts":{"lint":"eslint .","test":"jest","typecheck":"tsc --noEmit"}}"#,
    )]);
    let c = Brief::detect(&ws);
    assert_eq!(c.fmt, None);
    assert_eq!(c.lint.as_deref(), Some("npm run lint"));
    assert_eq!(c.typecheck.as_deref(), Some("npm run typecheck"));
    assert_eq!(
        c.test.as_deref(),
        Some("npx jest --findRelatedTests {file}")
    );

    let (_d, ws) = fixture(&[("pyproject.toml", "[project]\nname='x'\n")]);
    let c = Brief::detect(&ws);
    assert!(c.lint.unwrap().starts_with("ruff check"));
    assert_eq!(c.typecheck.as_deref(), Some("mypy ."));
    assert!(c.test.unwrap().starts_with("pytest"));

    let (_d, ws) = fixture(&[("go.mod", "module x\n")]);
    let c = Brief::detect(&ws);
    assert_eq!(c.lint.as_deref(), Some("go vet ./..."));
    assert_eq!(c.test.as_deref(), Some("go test ./..."));

    let (_d, ws) = fixture(&[]);
    assert!(Brief::detect(&ws).is_empty());
}

#[test]
fn a_brief_without_commands_gets_detected_ones() {
    let (_d, ws) = fixture(&[("Cargo.toml", "[workspace]\n")]);
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    std::fs::write(ws.join(".govrun/brief.md"), "## Rules\n- small\n").unwrap();
    let b = Brief::load_or_detect(&ws).unwrap();
    assert_eq!(b.rules, vec!["small"]);
    assert_eq!(b.commands.fmt.as_deref(), Some("cargo fmt --all --check"));

    std::fs::write(
        ws.join(".govrun/brief.md"),
        "## Commands\ntest: cargo test\n",
    )
    .unwrap();
    let b = Brief::load_or_detect(&ws).unwrap();
    assert_eq!(b.commands.fmt, None);
    assert_eq!(b.commands.test.as_deref(), Some("cargo test"));
}

#[test]
fn a_bad_command_is_dropped_and_the_rest_of_the_brief_stays() {
    let b = Brief::parse(
        "## Goal\nShip.\n## Rules\n- small\n## Commands\ntest: cargo test && npm test\nlint: cargo clippy\n## Never touch\n- vendor/**\n",
    )
    .unwrap();
    assert_eq!(b.goal, "Ship.");
    assert_eq!(b.rules, vec!["small"]);
    assert_eq!(b.never_touch.len(), 1);
    assert_eq!(b.commands.test, None);
    assert_eq!(b.commands.lint.as_deref(), Some("cargo clippy"));
    assert_eq!(b.warnings.len(), 1);
    let w = &b.warnings[0];
    assert_eq!(w.line, 6);
    assert!(
        w.reason.contains(r#"sh -c "cargo test && npm test""#),
        "{w}"
    );
    // The suggested form parses.
    let ok = Brief::parse("## Commands\ntest: sh -c \"cargo test && npm test\"\n").unwrap();
    assert!(ok.warnings.is_empty());
}

#[test]
fn a_placeholder_inside_a_shell_script_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let f = ws.join("a.py");
    assert!(resolve("sh -c \"pytest {file}\"", &ws, Some(&f)).is_err());
    let argv = resolve("sh -c 'pytest \"$1\"' _ {file}", &ws, Some(&f)).unwrap();
    assert_eq!(argv, vec!["sh", "-c", "pytest \"$1\"", "_", "a.py"]);
}

#[cfg(unix)]
#[test]
fn paths_through_a_symlinked_workspace_are_relative() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap().join("real");
    std::fs::create_dir_all(real.join("src")).unwrap();
    let link = dir.path().canonicalize().unwrap().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let rel = govrun_sense::brief::rel;
    assert_eq!(rel(&link, &real.join("src/a.rs")), "src/a.rs");
    assert_eq!(rel(&real, &link.join("src/new.rs")), "src/new.rs");
}

#[test]
fn empty_commands_are_placeholders_not_errors() {
    let template = "# Project brief\n\n## Goal\n\nWhat this repository is for.\n\n## Rules\n\n- Conventions.\n\n## Commands\n\n- Build:\n- Test:\n- Lint:\n\n## Never touch\n\n- vendor/**\n";
    let b = Brief::parse(template).unwrap();
    assert!(b.warnings.is_empty(), "{:?}", b.warnings);
    assert!(b.commands.is_empty());
    assert!(!b.has_commands, "placeholders leave detection on");
}

#[test]
fn no_placeholder_reaches_a_shell_script() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let f = ws.join("a.py");
    for c in [
        "sh -c 'pytest;{file}'",
        "sh -c {file}",
        "bash -ec 'pytest {file}'",
        "cmd /C pytest {file}",
        "pwsh -Command pytest {file}",
        "zsh -c x{crate}",
    ] {
        assert!(resolve(c, &ws, Some(&f)).is_err(), "{c}");
    }
    // Positional arguments after the script stay allowed.
    assert!(resolve("sh -c 'pytest \"$1\"' _ {file}", &ws, Some(&f)).is_ok());
    assert!(resolve("sh run-tests.sh {file}", &ws, Some(&f)).is_ok());
}

#[test]
fn a_learned_section_is_read_as_rules_and_is_not_unknown() {
    let text = "# Brief\n\n## Rules\n- keep it small\n\n## Learned (govrun /learn, 2026-09-24)\n- run cargo test -p one crate at a time\n- read files in ranges\n";
    let b = Brief::parse(text).unwrap();
    assert_eq!(
        b.rules,
        vec![
            "keep it small".to_string(),
            "run cargo test -p one crate at a time".to_string(),
            "read files in ranges".to_string(),
        ]
    );
    assert!(b.unknown_sections.is_empty(), "{:?}", b.unknown_sections);
}
