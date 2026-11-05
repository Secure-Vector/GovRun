//! `govrun doctor`'s harness lines: how much of the harness this repository
//! has (brief, the four sensor commands, structure rules, hooks), what each
//! gap costs, and how well an agent can work in the tree. Computed offline
//! from the files; durations come from sensor runs recorded in
//! `.govrun/sessions`, never from running anything here.

use std::path::{Path, PathBuf};

use crate::brief::{BRIEF_PATH, Brief};
use crate::drift::recent_sessions;

/// One harness item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Brief,
    Formatter,
    Linter,
    TypeCheck,
    Tests,
    StructureRules,
    Hooks,
}

impl Item {
    pub const ALL: [Item; 7] = [
        Item::Brief,
        Item::Formatter,
        Item::Linter,
        Item::TypeCheck,
        Item::Tests,
        Item::StructureRules,
        Item::Hooks,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Item::Brief => "brief",
            Item::Formatter => "formatter",
            Item::Linter => "linter",
            Item::TypeCheck => "type check",
            Item::Tests => "tests",
            Item::StructureRules => "structure rules",
            Item::Hooks => "hooks",
        }
    }

    /// What the gap costs, one fixed line per item.
    pub fn gap(self) -> &'static str {
        match self {
            Item::Brief => "no brief: every session starts without the project's rules",
            Item::Formatter => "no formatter: style fixes will cost model turns and review time",
            Item::Linter => "no linter: suspicious code reaches review unflagged",
            Item::TypeCheck => "no type check: type errors will cost model turns",
            Item::Tests => "no tests: nothing proves a change works",
            Item::StructureRules => "no structure rules: boundaries are enforced by review only",
            Item::Hooks => "no hooks: nothing runs before commits",
        }
    }
}

/// Which harness items a repository has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub items: Vec<(Item, bool)>,
}

/// A regular file (not a link) that can run as a hook: on unix any
/// execute bit set; elsewhere any regular file.
fn executable_hook(p: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(p) else {
        return false;
    };
    if !m.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `.husky` or `.githooks` counts only with at least one executable hook
/// file directly in it; an empty folder (or one holding only husky's `_`
/// runner folder) is not a hook.
fn hook_dir_has_hooks(dir: &Path) -> bool {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    std::fs::read_dir(dir).is_ok_and(|es| {
        es.filter_map(Result::ok)
            .any(|e| executable_hook(&e.path()))
    })
}

fn has_hooks(ws: &Path) -> bool {
    [".githooks", ".husky"]
        .iter()
        .any(|d| hook_dir_has_hooks(&ws.join(d)))
        || [
            ".pre-commit-config.yaml",
            ".pre-commit-config.yml",
            "lefthook.yml",
            "lefthook.yaml",
            "lefthook.toml",
            ".lefthook.yml",
        ]
        .iter()
        .any(|f| ws.join(f).is_file())
}

/// True when `program` is an executable file on `PATH`.
pub fn on_path(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    on_path_in(program, &paths)
}

/// [`on_path`] over the given `PATH` value. Relative entries (`.`, an
/// empty entry, `bin`) are skipped: they name whatever folder the process
/// runs in, which may be the workspace.
pub fn on_path_in(program: &str, paths: &std::ffi::OsStr) -> bool {
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(str::to_string)
            .chain(std::iter::once(String::new()))
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(paths)
        .filter(|d| d.is_absolute())
        .any(|d| {
            exts.iter()
                .any(|e| d.join(format!("{program}{e}")).is_file())
        })
}

fn package_json(ws: &Path) -> serde_json::Value {
    serde_json::from_str(&read(ws, "package.json")).unwrap_or(serde_json::Value::Null)
}

/// The command can run here: its program is on `PATH`, or the project
/// declares it (an npm script, an npm dependency, a pyproject entry).
fn runnable(ws: &Path, cmd: &str, has_bin: &dyn Fn(&str) -> bool) -> bool {
    let mut words = cmd.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let pkg = package_json(ws);
    let declared = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| pkg.get(k).and_then(|d| d.get(name)).is_some())
    };
    match program {
        "npm" | "yarn" | "pnpm" => {
            let script = match (words.next(), words.next()) {
                (Some("run"), Some(s)) => s,
                (Some(s), _) => s,
                _ => return false,
            };
            pkg.get("scripts").and_then(|s| s.get(script)).is_some()
        }
        "npx" => words.next().is_some_and(declared),
        _ => {
            has_bin(program)
                || declared(program)
                || pyproject_declares(&read(ws, "pyproject.toml"), program)
        }
    }
}

/// A requirement's distribution name, normalised (`Mypy_Extensions>=1`
/// is `mypy-extensions`).
fn requirement_name(req: &str) -> String {
    req.trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect::<String>()
        .to_ascii_lowercase()
        .replace(['_', '.'], "-")
}

/// The quoted strings on one TOML line, comments ignored.
fn toml_strings(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '#' => break,
            '"' | '\'' => {
                let mut cur = String::new();
                for x in chars.by_ref() {
                    if x == c {
                        break;
                    }
                    cur.push(x);
                }
                out.push(cur);
            }
            _ => {}
        }
    }
    out
}

/// Whether `pyproject.toml` really configures or depends on `program`: a
/// `[tool.<program>]` table, or `program` as a requirement in
/// `[project] dependencies`, `[project.optional-dependencies]`,
/// `[dependency-groups]`, or a key in a poetry dependency table. A mention
/// anywhere else (a comment, a description, a longer name) does not count.
pub fn pyproject_declares(text: &str, program: &str) -> bool {
    let want = requirement_name(program);
    if want.is_empty() {
        return false;
    }
    let mut table = String::new();
    // Inside a requirement array that spans lines.
    let mut in_array = false;
    for raw in text.lines() {
        let line = raw.trim();
        if in_array {
            if toml_strings(line)
                .iter()
                .any(|r| requirement_name(r) == want)
            {
                return true;
            }
            if line.split('#').next().unwrap_or("").contains(']') {
                in_array = false;
            }
            continue;
        }
        if line.starts_with('[') {
            table = line
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let tool = format!("tool.{want}");
            if table == tool || table.starts_with(&format!("{tool}.")) {
                return true;
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        let poetry = table == "tool.poetry.dependencies"
            || table == "tool.poetry.dev-dependencies"
            || (table.starts_with("tool.poetry.group.") && table.ends_with(".dependencies"));
        if poetry && requirement_name(&key) == want {
            return true;
        }
        let requirement_array = (table == "project" && key == "dependencies")
            || table == "project.optional-dependencies"
            || table == "dependency-groups";
        let value = value.trim_start();
        if requirement_array && value.starts_with('[') {
            if toml_strings(value)
                .iter()
                .any(|r| requirement_name(r) == want)
            {
                return true;
            }
            in_array = !value.split('#').next().unwrap_or("").contains(']');
        }
    }
    false
}

/// npm's placeholder test script (`echo "Error: no test specified" && exit 1`).
fn npm_default_test(ws: &Path, cmd: &str) -> bool {
    cmd.trim_start().starts_with("npm")
        && package_json(ws)
            .get("scripts")
            .and_then(|s| s.get("test"))
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.contains("no test specified"))
}

/// The brief counts when it is a regular file that parses and says more
/// than the empty template: a goal, a rule or a never-touch glob (the
/// template ships commands and a file-size rule, but none of these).
fn brief_has_content(ws: &Path) -> bool {
    let p = ws.join(BRIEF_PATH);
    if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
        return false;
    }
    match Brief::load(ws) {
        Ok(Some(b)) => {
            !b.goal.trim().is_empty() || !b.rules.is_empty() || !b.never_touch.is_empty()
        }
        _ => false,
    }
}

impl Coverage {
    /// From the brief (or the detected commands without one) and the files;
    /// programs are looked up on `PATH`.
    pub fn of(ws: &Path) -> Coverage {
        Coverage::of_with(ws, &on_path)
    }

    /// [`Coverage::of`] with the program lookup given (tests).
    pub fn of_with(ws: &Path, has_bin: &dyn Fn(&str) -> bool) -> Coverage {
        let brief_file = brief_has_content(ws);
        let brief = Brief::load_or_detect(ws).unwrap_or_else(|_| Brief {
            commands: Brief::detect(ws),
            ..Brief::default()
        });
        let c = &brief.commands;
        let items = vec![
            (Item::Brief, brief_file),
            (Item::Formatter, c.fmt.is_some()),
            (Item::Linter, c.lint.is_some()),
            // Only a type check that can run here counts.
            (
                Item::TypeCheck,
                c.typecheck
                    .as_deref()
                    .is_some_and(|t| runnable(ws, t, has_bin)),
            ),
            // npm's placeholder script is not a test command.
            (
                Item::Tests,
                c.test.as_deref().is_some_and(|t| !npm_default_test(ws, t)),
            ),
            (Item::StructureRules, !brief.structure.is_empty()),
            (Item::Hooks, has_hooks(ws)),
        ];
        Coverage { items }
    }

    pub fn count(&self) -> usize {
        self.items.iter().filter(|(_, ok)| *ok).count()
    }

    /// `harness 4 of 7`, for the pane header.
    pub fn short(&self) -> String {
        format!("harness {} of {}", self.count(), self.items.len())
    }

    /// `harness coverage   4 of 7   brief ✓  formatter ✓ …`
    pub fn line(&self) -> String {
        let marks: Vec<String> = self
            .items
            .iter()
            .map(|(i, ok)| format!("{} {}", i.label(), if *ok { "✓" } else { "✗" }))
            .collect();
        format!(
            "harness coverage   {} of {}   {}",
            self.count(),
            self.items.len(),
            marks.join("  ")
        )
    }

    /// `  gaps             no type check: … · no hooks: …`, when any.
    pub fn gaps_line(&self) -> Option<String> {
        let gaps: Vec<&str> = self
            .items
            .iter()
            .filter(|(_, ok)| !*ok)
            .map(|(i, _)| i.gap())
            .collect();
        (!gaps.is_empty()).then(|| format!("  gaps             {}", gaps.join(" · ")))
    }
}

/// How strongly the language's types catch mistakes before tests do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typing {
    Strong,
    Medium,
    Weak,
    Unknown,
}

impl Typing {
    pub fn word(self) -> &'static str {
        match self {
            Typing::Strong => "strong",
            Typing::Medium => "medium",
            Typing::Weak => "weak",
            Typing::Unknown => "unknown",
        }
    }
}

/// How well an agent can work in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Harnessability {
    pub language: String,
    pub typing: Typing,
    /// `15 crates`, `3 packages`.
    pub modules: String,
    /// The largest source file and its line count.
    pub largest: Option<(String, usize)>,
    /// The last recorded test run, in seconds.
    pub test_secs: Option<u64>,
    /// The last recorded build (type check) run, in seconds.
    pub build_secs: Option<u64>,
    /// Test files or test functions found in the tree.
    pub has_tests: bool,
}

const SOURCE_EXTS: [&str; 10] = [
    "rs", "go", "ts", "tsx", "js", "jsx", "mjs", "py", "java", "kt",
];

/// A project file, regular files only, at most 1 MiB.
fn read(ws: &Path, f: &str) -> String {
    use std::io::Read;
    let p = ws.join(f);
    if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
        return String::new();
    }
    let mut out = String::new();
    if let Ok(file) = std::fs::File::open(&p) {
        let _ = file.take(1024 * 1024).read_to_string(&mut out);
    }
    out
}

/// Folders never walked, git or not.
pub const SKIP_DIRS: [&str; 6] = ["target", "node_modules", ".git", "dist", "build", "vendor"];

fn walker(ws: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(ws)
        .hidden(true)
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
        })
        .build()
}

/// Lines in a file, counted by streaming (never loaded whole).
fn count_lines(p: &Path) -> usize {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(p) else {
        return 0;
    };
    let mut buf = [0u8; 64 * 1024];
    let (mut n, mut last) = (0usize, b'\n');
    loop {
        match f.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                n += buf[..k].iter().filter(|b| **b == b'\n').count();
                last = buf[k - 1];
            }
        }
    }
    n + usize::from(last != b'\n')
}

/// A test file or a file in a test folder: `tests/`, `test/`,
/// `__tests__/`, `spec/`, `*_test.*`, `test_*`, `*.test.*`, `*.spec.*`.
pub fn is_test_path(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let (dirs, file) = parts.split_at(parts.len().saturating_sub(1));
    let in_test_dir = dirs
        .iter()
        .any(|d| matches!(*d, "tests" | "test" | "__tests__" | "spec" | "specs"));
    let file = file.first().copied().unwrap_or("");
    let stem = file.split('.').next().unwrap_or("");
    in_test_dir
        || stem.ends_with("_test")
        || stem.starts_with("test_")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// Language and typing strength from the project files.
fn language(ws: &Path) -> (String, Typing) {
    let has = |f: &str| ws.join(f).is_file();
    if has("Cargo.toml") {
        return ("Rust".into(), Typing::Strong);
    }
    if has("go.mod") {
        return ("Go".into(), Typing::Strong);
    }
    if has("tsconfig.json") {
        let cfg = read(ws, "tsconfig.json");
        let strict = cfg
            .split('\n')
            .any(|l| l.contains("\"strict\"") && l.contains("true"));
        return if strict {
            ("TypeScript, strict".into(), Typing::Strong)
        } else {
            ("TypeScript".into(), Typing::Medium)
        };
    }
    if has("package.json") {
        return ("JavaScript".into(), Typing::Weak);
    }
    if has("pyproject.toml") || has("requirements.txt") || has("setup.py") {
        let typed = has("mypy.ini")
            || has("pyrightconfig.json")
            || read(ws, "pyproject.toml").contains("[tool.mypy]")
            || read(ws, "pyproject.toml").contains("[tool.pyright]");
        return if typed {
            ("Python, typed".into(), Typing::Medium)
        } else {
            ("Python".into(), Typing::Weak)
        };
    }
    ("unknown".into(), Typing::Unknown)
}

/// The source files under the workspace, `.gitignore` respected.
fn source_files(ws: &Path) -> Vec<PathBuf> {
    walker(ws)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| SOURCE_EXTS.contains(&e))
        })
        .collect()
}

fn manifests(ws: &Path, name: &str) -> usize {
    walker(ws)
        .filter_map(Result::ok)
        .filter(|e| e.file_name() == name && e.file_type().is_some_and(|t| t.is_file()))
        .count()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The last recorded duration of a sensor, in seconds, newest session first.
fn last_duration(ws: &Path, sensor: &str) -> Option<u64> {
    for session in recent_sessions(ws, 20) {
        for line in session.iter().rev() {
            if line["t"] == "sensor" && line["sensor"] == sensor {
                return line["duration_ms"].as_u64().map(|ms| ms.div_ceil(1000));
            }
        }
    }
    None
}

impl Harnessability {
    pub fn of(ws: &Path) -> Harnessability {
        let (language, typing) = language(ws);
        let modules = if ws.join("Cargo.toml").is_file() {
            let n = manifests(ws, "Cargo.toml");
            // A workspace root that only lists members is not a crate.
            let root_only = read(ws, "Cargo.toml").contains("[workspace]")
                && !read(ws, "Cargo.toml").contains("[package]");
            plural(n - usize::from(root_only && n > 1), "crate", "crates")
        } else if ws.join("go.mod").is_file() {
            plural(manifests(ws, "go.mod"), "module", "modules")
        } else if ws.join("package.json").is_file() {
            plural(manifests(ws, "package.json"), "package", "packages")
        } else {
            plural(
                std::fs::read_dir(ws)
                    .map(|d| {
                        d.filter_map(Result::ok)
                            .filter(|e| e.path().is_dir())
                            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                            .count()
                    })
                    .unwrap_or(0),
                "folder",
                "folders",
            )
        };
        let mut largest: Option<(String, usize)> = None;
        let mut has_tests = false;
        for f in source_files(ws) {
            let rel = crate::brief::rel(ws, &f);
            has_tests |= is_test_path(&rel);
            let n = count_lines(&f);
            if largest.as_ref().is_none_or(|(_, m)| n > *m) {
                largest = Some((rel, n));
            }
        }
        Harnessability {
            language,
            typing,
            modules,
            largest,
            test_secs: last_duration(ws, "test"),
            build_secs: last_duration(ws, "typecheck"),
            has_tests,
        }
    }

    /// `good`, `fair` or `poor`.
    pub fn verdict(&self) -> &'static str {
        let big = self.largest.as_ref().is_some_and(|(_, n)| *n > 2_000);
        match self.typing {
            Typing::Weak => "poor",
            Typing::Strong if !big && self.has_tests => "good",
            _ if !self.has_tests => "poor",
            _ => "fair",
        }
    }

    /// The single change that would help an agent most, first match wins:
    /// split a file over 2k lines, add a smoke test, add a type checker,
    /// note a slow build.
    pub fn one_change(&self) -> Option<String> {
        if let Some((f, n)) = &self.largest
            && *n > 2_000
        {
            return Some(format!(
                "split {f} ({} lines) so an agent can hold one file at a time",
                thousands(*n)
            ));
        }
        if !self.has_tests {
            return Some("add a smoke test so the harness can prove a change works".to_string());
        }
        if self.typing == Typing::Weak {
            return Some(
                "add a type checker (TypeScript strict, mypy or pyright) so mistakes surface before tests"
                    .to_string(),
            );
        }
        if self.build_secs.is_some_and(|s| s > 120) {
            return Some(format!(
                "the build takes {} s: every checked edit waits for it",
                self.build_secs.unwrap_or_default()
            ));
        }
        None
    }

    /// `harnessability     good · types: strong (Rust) · modules: … · tests: … · build: …`
    pub fn line(&self) -> String {
        let largest = match &self.largest {
            Some((_, n)) => format!(", largest {} lines", k_lines(*n)),
            None => String::new(),
        };
        let secs = |s: Option<u64>| s.map_or("unknown".to_string(), |s| format!("{s} s"));
        let tests = if self.has_tests {
            match self.test_secs {
                Some(s) => format!("last run {s} s"),
                None => "present, no run recorded".to_string(),
            }
        } else {
            "none found".to_string()
        };
        format!(
            "harnessability     {} · types: {} ({}) · modules: {}{largest} · tests: {tests} · build: {}",
            self.verdict(),
            self.typing.word(),
            self.language,
            self.modules,
            secs(self.build_secs)
        )
    }
}

/// `3,900`
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `4.1k`, or the plain count under a thousand.
fn k_lines(n: usize) -> String {
    if n < 1_000 {
        n.to_string()
    } else {
        format!("{:.1}k", n as f64 / 1_000.0)
    }
}

/// Everything `govrun doctor` prints about the harness, in order.
pub fn doctor_lines(ws: &Path) -> Vec<String> {
    let c = Coverage::of(ws);
    let h = Harnessability::of(ws);
    let mut out = vec![c.line()];
    out.extend(c.gaps_line());
    out.push(h.line());
    if let Some(change) = h.one_change() {
        out.push(format!("  one change       {change}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `.` on PATH names the folder the process runs in (for tests, the
    /// crate folder, which holds `Cargo.toml`): it is never searched.
    #[test]
    fn relative_path_entries_are_skipped() {
        let dot = std::ffi::OsString::from(".");
        assert!(!on_path_in("Cargo.toml", &dot));
        let empty_entry = std::env::join_paths(["", "src"]).unwrap();
        assert!(!on_path_in("Cargo.toml", &empty_entry));
        assert!(!on_path_in("lib.rs", &empty_entry));
        let cwd = std::env::current_dir().unwrap();
        assert!(on_path_in("Cargo.toml", cwd.as_os_str()));
    }

    #[test]
    fn numbers_read_as_the_doctor_lines() {
        assert_eq!(thousands(3_900), "3,900");
        assert_eq!(thousands(12_345_678), "12,345,678");
        assert_eq!(thousands(999), "999");
        assert_eq!(k_lines(4_100), "4.1k");
        assert_eq!(k_lines(812), "812");
    }
}
