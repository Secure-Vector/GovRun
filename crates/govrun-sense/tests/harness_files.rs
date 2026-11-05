//! `doctor`'s coverage and harnessability lines, `init`'s templates and
//! `/gc`'s drift collection, on fixture repositories.

use std::path::Path;

use govrun_sense::coverage::{Coverage, Harnessability, Item, Typing, doctor_lines};
use govrun_sense::drift::{DRIFT_SESSIONS, DriftKind, DriftProposal, StaleFact, apply, collect};
use govrun_sense::templates::{Stack, after_init, brief};
use govrun_sense::{Brief, Proposal};
use serde_json::json;

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// Coverage with every program found, so results do not depend on the
/// test machine's PATH.
fn cov(ws: &Path) -> Coverage {
    Coverage::of_with(ws, &|_| true)
}

fn rust_repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    write(d.path(), "tests/smoke.rs", "#[test]\nfn smoke() {}\n");
    write(
        d.path(),
        "src/lib.rs",
        "pub fn a() {}\n#[test]\nfn t() {}\n",
    );
    d
}

#[test]
fn coverage_counts_the_seven_items_on_four_repos() {
    // All seven.
    let all = rust_repo();
    write(
        all.path(),
        ".govrun/brief.md",
        "## Goal\nShip it.\n## Commands\n- fmt: cargo fmt\n- lint: cargo clippy\n- typecheck: cargo check\n- test: cargo test\n## Structure\n- max-file-lines: 800\n",
    );
    write(
        all.path(),
        ".githooks/pre-commit",
        "#!/bin/sh\ncargo fmt --check\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = all.path().join(".githooks/pre-commit");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let c = cov(all.path());
    assert_eq!(c.count(), 7);
    assert_eq!(c.gaps_line(), None);
    assert_eq!(c.short(), "harness 7 of 7");

    // None.
    let none = tempfile::tempdir().unwrap();
    let c = cov(none.path());
    assert_eq!(c.count(), 0);
    assert!(
        c.line()
            .starts_with("harness coverage   0 of 7   brief ✗  formatter ✗")
    );

    // Rust, no brief: the detected commands count.
    let rust = rust_repo();
    let c = cov(rust.path());
    assert_eq!(c.count(), 4);
    assert_eq!(
        c.line(),
        "harness coverage   4 of 7   brief ✗  formatter ✓  linter ✓  type check ✓  tests ✓  structure rules ✗  hooks ✗"
    );
    assert_eq!(
        c.gaps_line().unwrap(),
        "  gaps             no brief: every session starts without the project's rules · no structure rules: boundaries are enforced by review only · no hooks: nothing runs before commits"
    );

    // Node with only a test script and a pre-commit config.
    let node = tempfile::tempdir().unwrap();
    write(
        node.path(),
        "package.json",
        r#"{"scripts": {"test": "node t.js"}}"#,
    );
    write(node.path(), ".pre-commit-config.yaml", "repos: []\n");
    let c = cov(node.path());
    assert_eq!(c.count(), 2);
    assert!(c.items.contains(&(Item::Tests, true)));
    assert!(c.items.contains(&(Item::Hooks, true)));
    assert!(c.gaps_line().unwrap().contains(Item::TypeCheck.gap()));
}

#[test]
fn harnessability_classifies_typing_and_picks_one_change() {
    let rust = rust_repo();
    let h = Harnessability::of(rust.path());
    assert_eq!(h.typing, Typing::Strong);
    assert_eq!(h.modules, "1 crate");
    assert_eq!(h.verdict(), "good");
    assert_eq!(h.one_change(), None);

    // A file over 2k lines is the first thing to change.
    let body: String = (0..2_500)
        .map(|i| format!("pub fn f{i}() {{}}\n"))
        .collect();
    write(rust.path(), "src/big.rs", &body);
    let h = Harnessability::of(rust.path());
    assert_eq!(
        h.one_change().unwrap(),
        "split src/big.rs (2,500 lines) so an agent can hold one file at a time"
    );
    assert_eq!(h.verdict(), "fair");

    // Untyped Python without tests: add a smoke test first.
    let py = tempfile::tempdir().unwrap();
    write(py.path(), "requirements.txt", "requests\n");
    write(py.path(), "app/main.py", "print('hi')\n");
    let h = Harnessability::of(py.path());
    assert_eq!(h.typing, Typing::Weak);
    assert_eq!(h.verdict(), "poor");
    assert!(h.one_change().unwrap().starts_with("add a smoke test"));
    // With a test, the missing type checker is next.
    write(py.path(), "tests/test_main.py", "def test_x():\n    pass\n");
    let h = Harnessability::of(py.path());
    assert!(h.one_change().unwrap().starts_with("add a type checker"));

    // TypeScript strict is strong; loose is medium.
    let ts = tempfile::tempdir().unwrap();
    write(ts.path(), "package.json", "{}");
    write(
        ts.path(),
        "tsconfig.json",
        "{\n  \"compilerOptions\": {\n    \"strict\": true\n  }\n}\n",
    );
    assert_eq!(Harnessability::of(ts.path()).typing, Typing::Strong);
    write(ts.path(), "tsconfig.json", "{}\n");
    assert_eq!(Harnessability::of(ts.path()).typing, Typing::Medium);
}

#[test]
fn durations_come_from_recorded_sensor_runs() {
    let rust = rust_repo();
    let line = |sensor: &str, ms: u64| {
        json!({"t": "sensor", "turn": 1, "sensor": sensor, "findings": 0, "failed": false, "duration_ms": ms})
            .to_string()
    };
    write(
        rust.path(),
        ".govrun/sessions/a.jsonl",
        &format!("{}\n{}\n", line("test", 38_000), line("typecheck", 41_000)),
    );
    let lines = doctor_lines(rust.path());
    assert_eq!(lines[0], Coverage::of(rust.path()).line());
    let h = lines
        .iter()
        .find(|l| l.starts_with("harnessability"))
        .unwrap();
    assert_eq!(
        h,
        "harnessability     good · types: strong (Rust) · modules: 1 crate, largest 3 lines · tests: last run 38 s · build: 41 s"
    );
}

#[test]
fn every_template_parses_back_with_its_detected_commands() {
    type Fixture<'a> = (&'a str, &'a [(&'a str, &'a str)], Stack);
    let fixtures: [Fixture; 6] = [
        ("rust", &[("Cargo.toml", "[package]\n")], Stack::Rust),
        (
            "node",
            &[("package.json", r#"{"scripts":{"test":"jest"}}"#)],
            Stack::Node,
        ),
        (
            "ts",
            &[("package.json", "{}"), ("tsconfig.json", "{}")],
            Stack::TypeScript,
        ),
        (
            "python",
            &[("pyproject.toml", "[project]\n")],
            Stack::Python,
        ),
        ("go", &[("go.mod", "module x\n")], Stack::Go),
        ("generic", &[], Stack::Generic),
    ];
    for (name, files, stack) in fixtures {
        let d = tempfile::tempdir().unwrap();
        for (f, body) in files {
            write(d.path(), f, body);
        }
        assert_eq!(Stack::detect(d.path()), stack, "{name}");
        let text = brief(d.path(), "GovRun");
        let b = Brief::parse(&text).unwrap_or_else(|e| panic!("{name}: {e:?}\n{text}"));
        assert!(b.warnings.is_empty(), "{name}: {:?}", b.warnings);
        assert!(b.unknown_sections.is_empty(), "{name}");
        assert_eq!(b.commands, Brief::detect(d.path()), "{name}");
        assert_eq!(b.structure.len(), 1, "{name}");
        assert!(b.never_touch.is_empty(), "{name}");
        assert!(b.rules.is_empty(), "{name}: comments are not rules");
        assert!(text.contains("without a shell"));
    }
    // The generic template keeps empty placeholders.
    let d = tempfile::tempdir().unwrap();
    assert!(brief(d.path(), "GovRun").contains("- test:\n"));
}

#[test]
fn init_writes_the_template_and_force_overwrites() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", "plain");
    // A brief init just wrote becomes the template.
    let lines = after_init(
        d.path(),
        &["wrote .govrun/brief.md".into()],
        false,
        "GovRun",
    )
    .unwrap();
    assert_eq!(lines[0], "template rust · .govrun/brief.md");
    assert!(lines[1].starts_with("harness coverage   "), "{}", lines[1]);
    let t = std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap();
    assert!(t.contains("- fmt: cargo fmt --all"));
    // A brief the user kept stays.
    write(d.path(), ".govrun/brief.md", "mine");
    let lines = after_init(d.path(), &["kept .govrun/brief.md".into()], false, "GovRun").unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap(),
        "mine"
    );
    // --force overwrites it.
    let lines = after_init(d.path(), &["kept .govrun/brief.md".into()], true, "GovRun").unwrap();
    assert_eq!(lines[0], "template rust · .govrun/brief.md (overwritten)");
    assert!(
        std::fs::read_to_string(d.path().join(".govrun/brief.md"))
            .unwrap()
            .contains("## Structure")
    );
}

fn session(dir: &Path, name: &str, lines: &[serde_json::Value]) {
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    write(dir, &format!(".govrun/sessions/{name}.jsonl"), &body);
}

fn issue(rule: &str, fires: u32) -> serde_json::Value {
    json!({"t": "issue", "turn": 1, "issue": {
        "rule": rule, "file": "src/a.rs",
        "issue": {"count": fires, "first_turn": 1, "last_turn": 1, "promoted": fires >= 2},
        "state": {"fires": fires, "promoted": fires >= 2, "paused": fires >= 3,
                  "guide": format!("guide: {rule} · name things plainly")}
    }})
}

fn sensor(name: &str, failed: bool) -> serde_json::Value {
    json!({"t": "sensor", "turn": 1, "sensor": name, "findings": 1, "failed": failed, "duration_ms": 900})
}

const BRIEF: &str = "## Rules\n\n- keep diffs small\n- clippy::needless_clone is not allowed\n\n## Commands\n\n- fmt: cargo fmt\n- lint: cargo clippy\n- test: cargo test\n\n## Structure\n\n- max-file-lines: 800\n";

#[test]
fn drift_finds_the_four_kinds_and_this_sessions_proposals() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", BRIEF);
    for i in 0..DRIFT_SESSIONS {
        let mut lines = vec![sensor("lint", true), issue("clippy::needless_clone", 1)];
        if i < 2 {
            lines.push(issue("E0425", 3));
        }
        session(d.path(), &format!("s{i}"), &lines);
    }
    let stale = [StaleFact {
        id: "f1".into(),
        text: "the parser lives in src/old.rs".into(),
        files: vec!["src/old.rs".into()],
    }];
    let proposals = [Proposal {
        rule: "E0599".into(),
        text: "- call only methods that exist".into(),
        count: 2,
    }];
    let r = collect(d.path(), &stale, &proposals);
    let kinds: Vec<DriftKind> = r.items.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        vec![
            DriftKind::StaleFact,
            DriftKind::UnusedRule,
            DriftKind::UnusedRule,
            DriftKind::FailingSensor,
            DriftKind::ContradictedGuide,
            DriftKind::Proposal
        ],
        "{:#?}",
        r.items
    );
    // The exercised rule is not reported; the other two are.
    let unused: Vec<&str> = r
        .items
        .iter()
        .filter(|i| i.kind == DriftKind::UnusedRule)
        .map(|i| i.text.as_str())
        .collect();
    assert!(unused[0].ends_with("keep diffs small"));
    assert!(unused[1].ends_with("max-file-lines: 800"));
    assert_eq!(
        r.items[3].proposal,
        Some(DriftProposal::RemoveSensor {
            sensor: "lint".into()
        })
    );
    assert_eq!(
        r.items[4].proposal,
        Some(DriftProposal::AddBriefLine {
            section: "Rules".into(),
            line: "- E0425 · name things plainly".into()
        })
    );
    let lines = r.lines();
    assert!(lines[0].starts_with("gc · 6 items"));
    assert!(lines[1].starts_with(" 1  stale fact · the parser lives in src/old.rs"));
    assert!(lines[1].ends_with("→ retract the fact"));
}

#[test]
fn too_little_history_reports_no_unused_rules_and_an_empty_report_says_so() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", BRIEF);
    session(d.path(), "only", &[sensor("lint", false)]);
    let r = collect(d.path(), &[], &[]);
    assert!(r.items.is_empty(), "{:#?}", r.items);
    assert_eq!(r.lines(), vec!["gc · nothing drifted".to_string()]);
}

#[test]
fn accepted_proposals_change_only_their_line() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", BRIEF);
    let read = || std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap();

    assert!(
        apply(
            d.path(),
            &DriftProposal::EditBriefLine {
                old: "- keep diffs small".into(),
                new: None,
            },
        )
        .unwrap()
    );
    assert_eq!(read(), BRIEF.replace("- keep diffs small\n", ""));

    assert!(
        apply(
            d.path(),
            &DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: "- name things plainly".into(),
            },
        )
        .unwrap()
    );
    assert!(
        read().contains(
            "- clippy::needless_clone is not allowed\n- name things plainly\n\n## Commands"
        )
    );

    assert!(
        apply(
            d.path(),
            &DriftProposal::RemoveSensor {
                sensor: "lint".into()
            }
        )
        .unwrap()
    );
    let now = read();
    assert!(!now.contains("- lint: cargo clippy"));
    assert!(now.contains("- fmt: cargo fmt\n- test: cargo test"));
    assert!(Brief::parse(&now).unwrap().warnings.is_empty());

    // A line that is gone changes nothing; a fact is not a brief edit.
    let before = read();
    assert!(
        !apply(
            d.path(),
            &DriftProposal::EditBriefLine {
                old: "- not there".into(),
                new: Some("- x".into())
            }
        )
        .unwrap()
    );
    assert!(!apply(d.path(), &DriftProposal::RetractFact { id: "f".into() }).unwrap());
    assert_eq!(read(), before);
    // No temp file left behind.
    let left: Vec<_> = std::fs::read_dir(d.path().join(".govrun"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty());
}

#[test]
fn a_type_check_counts_only_when_it_can_run_and_npm_placeholders_never_do() {
    // pyproject without mypy anywhere: detected `mypy .` cannot run.
    let py = tempfile::tempdir().unwrap();
    write(py.path(), "pyproject.toml", "[project]\nname = \"x\"\n");
    let none = Coverage::of_with(py.path(), &|_| false);
    assert!(none.items.contains(&(Item::TypeCheck, false)));
    let found = Coverage::of_with(py.path(), &|p| p == "mypy");
    assert!(found.items.contains(&(Item::TypeCheck, true)));
    // Declared in the project: counts without PATH.
    write(
        py.path(),
        "pyproject.toml",
        "[project]\nname = \"x\"\n[project.optional-dependencies]\ndev = [\"mypy\"]\n",
    );
    assert!(
        Coverage::of_with(py.path(), &|_| false)
            .items
            .contains(&(Item::TypeCheck, true))
    );

    // npm's placeholder test script is not a test command.
    let node = tempfile::tempdir().unwrap();
    write(
        node.path(),
        "package.json",
        r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#,
    );
    assert!(cov(node.path()).items.contains(&(Item::Tests, false)));
}

#[test]
fn test_files_are_found_by_name_and_folder_not_by_substring() {
    use govrun_sense::coverage::is_test_path;
    assert!(!is_test_path("src/attestation.rs"));
    assert!(!is_test_path("src/latest.py"));
    assert!(is_test_path("tests/api.rs"));
    assert!(is_test_path("pkg/foo_test.go"));
    assert!(is_test_path("app/test_main.py"));
    assert!(is_test_path("web/button.test.tsx"));
    assert!(is_test_path("src/__tests__/a.js"));
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    write(d.path(), "src/attestation.rs", "pub fn a() {}\n");
    assert!(!Harnessability::of(d.path()).has_tests);
}

#[test]
fn build_output_folders_are_never_walked_even_without_git() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", "{}");
    write(d.path(), "src/app.js", "let a = 1;\n");
    let huge: String = (0..5_000).map(|i| format!("var x{i} = {i};\n")).collect();
    for dir in ["node_modules/lib", "dist", "build", "vendor", "target"] {
        write(d.path(), &format!("{dir}/big.js"), &huge);
    }
    let h = Harnessability::of(d.path());
    assert_eq!(h.largest, Some(("src/app.js".to_string(), 1)));
    assert_eq!(
        h.one_change().unwrap(),
        "add a smoke test so the harness can prove a change works"
    );
}

#[test]
fn comments_close_on_their_line_and_an_open_one_is_an_error() {
    let b = Brief::parse("## Rules\n<!-- note --> - keep it small\n- and tidy\n").unwrap();
    assert_eq!(
        b.rules,
        vec!["keep it small".to_string(), "and tidy".to_string()]
    );
    let e = Brief::parse("## Rules\n- one\n<!-- never closed\n- two\n").unwrap_err();
    assert_eq!(e.line, 3);
    assert!(e.reason.contains("never closed"), "{e:?}");
}

#[test]
fn an_edit_never_touches_a_line_inside_a_comment_or_a_fence() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", &brief(d.path(), "GovRun"));
    // The template's Rules comment holds `- keep public functions documented`.
    let before = std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap();
    assert!(before.contains("     - keep public functions documented"));
    let changed = apply(
        d.path(),
        &DriftProposal::EditBriefLine {
            old: "- keep public functions documented".into(),
            new: None,
        },
    )
    .unwrap();
    assert!(!changed);
    write(
        d.path(),
        ".govrun/brief.md",
        "## Rules\n```\n- fenced\n```\n- fenced\n",
    );
    assert!(
        apply(
            d.path(),
            &DriftProposal::EditBriefLine {
                old: "- fenced".into(),
                new: None
            }
        )
        .unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap(),
        "## Rules\n```\n- fenced\n```\n"
    );
    // A new line cannot smuggle in a second one.
    assert!(
        apply(
            d.path(),
            &DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: "- a\n## Commands\n- test: rm -rf x".into()
            }
        )
        .is_err()
    );
}

#[test]
fn an_accept_after_the_brief_changed_is_refused() {
    let d = rust_repo();
    write(d.path(), ".govrun/brief.md", BRIEF);
    for i in 0..DRIFT_SESSIONS {
        session(d.path(), &format!("s{i}"), &[sensor("lint", true)]);
    }
    let mut r = collect(d.path(), &[], &[]);
    // Two accepts in a row work: each takes the new stamp.
    let first = r
        .items
        .iter()
        .position(|i| i.kind == DriftKind::UnusedRule)
        .unwrap();
    assert!(r.accept(d.path(), first).unwrap());
    let second = r
        .items
        .iter()
        .rposition(|i| i.kind == DriftKind::UnusedRule)
        .unwrap();
    assert!(r.accept(d.path(), second).unwrap());
    let lint = r
        .items
        .iter()
        .position(|i| i.kind == DriftKind::FailingSensor)
        .unwrap();
    // Someone edits the brief meanwhile.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let edited = std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap() + "\n- mine\n";
    write(d.path(), ".govrun/brief.md", &edited);
    let e = r.accept(d.path(), lint).unwrap_err();
    assert!(e.to_string().contains("changed since /gc looked"), "{e}");
    assert_eq!(
        std::fs::read_to_string(d.path().join(".govrun/brief.md")).unwrap(),
        edited
    );
}

#[cfg(unix)]
#[test]
fn links_are_refused_for_the_brief_and_skipped_for_session_logs() {
    let d = rust_repo();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("elsewhere.md");
    std::fs::write(&target, BRIEF).unwrap();
    std::fs::create_dir_all(d.path().join(".govrun")).unwrap();
    std::os::unix::fs::symlink(&target, d.path().join(".govrun/brief.md")).unwrap();
    assert!(
        apply(
            d.path(),
            &DriftProposal::EditBriefLine {
                old: "- keep diffs small".into(),
                new: None
            }
        )
        .is_err()
    );
    assert!(after_init(d.path(), &[], true, "GovRun").is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), BRIEF);

    // A session log that is a link to an endless device is skipped.
    std::fs::create_dir_all(d.path().join(".govrun/sessions")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", d.path().join(".govrun/sessions/zero.jsonl")).unwrap();
    session(d.path(), "real", &[sensor("lint", false)]);
    let s = govrun_sense::drift::recent_sessions(d.path(), 5);
    assert_eq!(s.len(), 1);
}
