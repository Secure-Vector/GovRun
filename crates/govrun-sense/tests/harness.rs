use std::path::{Path, PathBuf};
use std::time::Duration;

use govrun_context::Layer;
use govrun_provider::ToolSpec;
use govrun_sense::{
    Brief, Escalation, Finding, GuideLog, Guides, IssueLedger, IssueRecord, RepoMap, Sensor,
};

fn finding(rule: &str, file: &str) -> Finding {
    Finding {
        sensor: Sensor::Lint,
        rule: rule.into(),
        file: Some(PathBuf::from(file)),
        line: Some(1),
        message: "unused import".into(),
        hint: Some("remove it".into()),
    }
}

#[test]
fn a_rule_is_pinned_at_two_fires_and_pauses_at_three() {
    let mut l = IssueLedger::new();
    // One fire hitting two files counts once for the rule.
    let (e, recs) = l.observe(&[finding("F401", "a.py"), finding("F401", "b.py")], &[], 1);
    assert!(e.is_empty());
    assert_eq!(recs.len(), 2);
    assert_eq!(l.rules["F401"].fires, 1);

    let (e, _) = l.observe(&[finding("F401", "c.py")], &[], 2);
    assert_eq!(
        e,
        vec![Escalation::Pin {
            rule: "F401".into(),
            text: "guide: F401 · remove it".into()
        }]
    );
    let (e, _) = l.observe(&[finding("F401", "a.py")], &[PathBuf::from("a.py")], 3);
    assert_eq!(
        e,
        vec![Escalation::Pause {
            rule: "F401".into()
        }]
    );
    let a = &l.entries[&("F401".to_string(), "a.py".to_string())];
    assert_eq!(
        (a.count, a.first_turn, a.last_turn, a.promoted),
        (2, 1, 3, true)
    );
    // A fourth fire neither pins nor pauses again.
    let (e, _) = l.observe(&[finding("F401", "a.py")], &[], 4);
    assert!(e.is_empty());
}

#[test]
fn informational_rules_never_count() {
    let mut l = IssueLedger::new();
    for t in 1..=3 {
        let (e, recs) = l.observe(
            &[finding("formatted", "a.rs"), finding("timeout", "")],
            &[],
            t,
        );
        assert!(e.is_empty() && recs.is_empty());
    }
    assert!(l.rules.is_empty());
}

#[test]
fn the_ledger_restores_from_its_records_and_proposes_rules() {
    let mut l = IssueLedger::new();
    let mut log: Vec<IssueRecord> = Vec::new();
    for t in 1..=2 {
        log.extend(
            l.observe(
                &[finding("E0425", "src/a.rs")],
                &[PathBuf::from("src/a.rs")],
                t,
            )
            .1,
        );
    }
    log.extend(l.observe(&[finding("clippy::x", "src/b.rs")], &[], 3).1);
    let json: Vec<String> = log
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect();
    let back: Vec<IssueRecord> = json
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let r = IssueLedger::restore(&back);
    assert_eq!(r.entries, l.entries);
    assert_eq!(r.rules, l.rules);
    assert_eq!(
        r.guides(),
        vec![("E0425".to_string(), "guide: E0425 · remove it".to_string())]
    );
    // The restored ledger keeps counting: the next fire pauses.
    let mut r = r;
    let (e, _) = r.observe(
        &[finding("E0425", "src/a.rs")],
        &[PathBuf::from("src/a.rs")],
        4,
    );
    assert_eq!(
        e,
        vec![Escalation::Pause {
            rule: "E0425".into()
        }]
    );
    let p = r.proposals();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].rule, "E0425");
    assert_eq!(p[0].text, "- E0425 · remove it");
    assert_eq!(p[0].count, 3);
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        cache: false,
    }
}

#[test]
fn guides_compose_layers_and_log_once() {
    let b = Brief::parse(
        "## Goal\nShip it.\n## Rules\n- small diffs\n## Commands\ntest: cargo test\n## Never touch\n- vendor/**\n",
    )
    .unwrap();
    let blocks = Guides::compose(
        Some(&b),
        &[spec("read"), spec("edit"), spec("bash"), spec("mystery")],
        "facts: x",
        "Repository map:\nsrc/a.rs (3 lines)",
    );
    let sources: Vec<(&str, Layer)> = blocks
        .iter()
        .map(|g| (g.source.as_str(), g.layer))
        .collect();
    assert_eq!(
        sources,
        vec![
            ("brief", Layer::StablePrefix),
            ("tools", Layer::StablePrefix),
            ("memory", Layer::MemoryDigest),
            ("repo-map", Layer::MemoryDigest),
        ]
    );
    assert!(blocks[0].text.contains("Ship it.") && blocks[0].text.contains("- small diffs"));
    assert!(blocks[0].text.contains("- vendor/**"));
    assert!(
        blocks[1].text.contains("`cargo test`"),
        "{}",
        blocks[1].text
    );
    assert!(!blocks[1].text.contains("mystery"));
    assert!(blocks.iter().all(|g| g.tokens > 0));

    // Without a brief or a digest only the tool guidance remains.
    let bare = Guides::compose(None, &[spec("read")], "", "");
    assert_eq!(bare.len(), 1);

    let mut log = GuideLog::default();
    assert!(log.fresh("tools", "a"));
    assert!(!log.fresh("tools", "a"));
    assert!(log.fresh("tools", "b"));
    assert!(log.fresh("repo-map", "a"));
}

#[test]
fn the_brief_block_is_capped() {
    let b = Brief::parse(&format!("## Goal\n{}\n", "word ".repeat(10_000))).unwrap();
    let blocks = Guides::compose(Some(&b), &[], "", "");
    assert!(blocks[0].tokens <= govrun_sense::guides::BRIEF_TOKENS);
}

fn ws() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().canonicalize().unwrap();
    (d, p)
}

fn put(ws: &Path, name: &str, body: &str) -> PathBuf {
    let p = ws.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, body).unwrap();
    p
}

#[test]
fn repo_map_builds_caches_and_refreshes_changed_files_only() {
    let (_d, ws) = ws();
    put(
        &ws,
        "src/lib.rs",
        "pub fn alpha() {\n    inner();\n}\n\npub struct Beta;\n",
    );
    put(&ws, "src/util/mod.rs", "fn gamma() {}\n");
    put(&ws, "target/debug/x.rs", "fn skipped() {}\n");
    put(&ws, "node_modules/p/i.js", "function skipped() {}\n");
    std::fs::write(ws.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    put(&ws, ".gitignore", "ignored.rs\n");
    put(&ws, "ignored.rs", "fn no() {}\n");

    let map = RepoMap::build(&ws);
    let keys: Vec<&str> = map.files.keys().map(String::as_str).collect();
    assert_eq!(keys, vec![".gitignore", "src/lib.rs", "src/util/mod.rs"]);
    assert_eq!(map.files["src/lib.rs"].symbols, vec!["alpha", "Beta"]);
    assert_eq!(map.files["src/lib.rs"].lines, 5);
    assert!(ws.join(".govrun/map.json").is_file());

    // A second build from the cache outlines nothing.
    let mut map = RepoMap::build(&ws);
    assert_eq!(map.outlined, 0);

    // Change one file's size, touch another's mtime: each re-outlined once.
    put(&ws, "src/util/mod.rs", "fn gamma() {}\nfn delta() {}\n");
    assert_eq!(map.refresh(), 1);
    assert_eq!(map.files["src/util/mod.rs"].symbols, vec!["gamma", "delta"]);
    let f = std::fs::File::options()
        .write(true)
        .open(ws.join("src/lib.rs"))
        .unwrap();
    f.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    assert_eq!(map.refresh(), 1);
    assert_eq!(map.refresh(), 0);

    std::fs::remove_file(ws.join("src/util/mod.rs")).unwrap();
    map.refresh();
    assert!(!map.files.contains_key("src/util/mod.rs"));
}

#[test]
fn repo_map_slices_nearest_first_within_budget() {
    let (_d, ws) = ws();
    put(&ws, "a/x.rs", "fn ax() {}\n");
    put(&ws, "a/b/y.rs", "fn aby() {}\n");
    put(&ws, "a/b/c/z.rs", "fn abcz() {}\n");
    put(&ws, "d/w.rs", "fn dw() {}\n");
    put(&ws, "top.rs", "fn top() {}\n");
    let map = RepoMap::build(&ws);

    let s = map.slice(&[ws.join("a/b/y.rs")], 3_000);
    let order: Vec<&str> = s
        .lines()
        .skip(1)
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    assert_eq!(
        order,
        vec!["a/b/y.rs", "a/x.rs", "a/b/c/z.rs", "top.rs", "d/w.rs"]
    );
    assert!(s.contains("a/b/y.rs (1 lines): aby"), "{s}");
    assert_eq!(s, map.slice(&[ws.join("a/b/y.rs")], 3_000), "deterministic");

    let small = map.slice(&[ws.join("a/b/y.rs")], 30);
    assert!(small.lines().count() < s.lines().count());
    assert!(small.lines().nth(1).unwrap().starts_with("a/b/y.rs"));

    let whole = map.slice(&[], 3_000);
    let dirs: Vec<&str> = whole
        .lines()
        .skip(1)
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    assert_eq!(dirs, vec!["./", "a/", "a/b/", "a/b/c/", "d/"]);
    assert!(whole.contains("a/ (1 files, 1 lines): ax"), "{whole}");
    assert_eq!(map.slice(&[], 1), "");
}

#[cfg(unix)]
mod sensors {
    use super::*;
    use govrun_sense::{Sensors, correction};

    /// Sets a process variable for one test and puts the old value back
    /// when dropped (a failed assertion too), so no later test in this
    /// binary sees it.
    struct EnvGuard(&'static str, Option<std::ffi::OsString>);

    impl EnvGuard {
        fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> EnvGuard {
            let old = std::env::var_os(name);
            // SAFETY: test-only; the value is restored on drop, and the
            // other tests here read the environment only through std.
            unsafe { std::env::set_var(name, value) };
            EnvGuard(name, old)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe {
                match &self.1 {
                    Some(v) => std::env::set_var(self.0, v),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    fn script(ws: &Path, name: &str, body: &str) {
        put(ws, name, &format!("#!/bin/sh\n{body}\n"));
    }

    fn brief(text: &str) -> Brief {
        Brief::parse(text).unwrap()
    }

    #[tokio::test]
    async fn after_edit_runs_every_sensor_in_order() {
        let (_d, ws) = ws();
        let file = put(&ws, "app/mod.py", "import os\n");
        put(&ws, "tests/test_mod.py", "def test_x(): pass\n");
        script(&ws, "fmt.sh", "printf 'import os\\n\\n' > app/mod.py");
        script(
            &ws,
            "lint.sh",
            "echo 'app/mod.py:1:8: F401 [*] `os` imported but unused'; exit 1",
        );
        script(&ws, "types.sh", "exit 0");
        let b = brief(
            "## Commands\nfmt: sh fmt.sh\nlint: sh lint.sh\ntypecheck: sh types.sh\ntest: pytest -q\n## Structure\n- max-file-lines: 1\n",
        );
        let s = Sensors::new(&b, &ws, Duration::from_secs(20));
        let reports = s.after_edit(std::slice::from_ref(&file)).await;
        let kinds: Vec<Sensor> = reports.iter().map(|r| r.sensor).collect();
        // The failing lint skips the tests.
        assert_eq!(
            kinds,
            vec![
                Sensor::Fmt,
                Sensor::Lint,
                Sensor::Typecheck,
                Sensor::Structure
            ]
        );
        assert_eq!(reports[0].findings[0].rule, "formatted");
        assert_eq!(reports[1].exit, Some(1));
        assert_eq!(reports[1].findings[0].rule, "F401");
        assert!(reports[2].findings.is_empty());
        assert_eq!(reports[3].findings[0].rule, "max-file-lines");
        let c = correction(&reports).unwrap();
        assert!(c.contains("F401 · app/mod.py:1"), "{c}");
        assert!(!c.contains("#!/bin/sh"));
    }

    #[tokio::test]
    async fn tests_narrow_to_the_matching_test_file() {
        let (_d, ws) = ws();
        let file = put(&ws, "app/mod.py", "x = 1\n");
        put(&ws, "tests/test_mod.py", "\n");
        // A fake `pytest` on the command line: echo the arguments back.
        script(
            &ws,
            "pytest",
            "for a; do last=$a; done; echo \"FAILED $last::test_x - args $*\"; exit 1",
        );
        let b = brief("## Commands\ntest: sh pytest -q\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(20));
        let r = s.after_edit(&[file]).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].sensor, Sensor::Test);
        // `sh pytest` is not a plain pytest command, so no narrowing:
        assert_eq!(r[0].command, "sh pytest -q");

        let b = brief("## Commands\ntest: pytest -q\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(20));
        let path = format!(
            "{}:{}",
            ws.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // The fake only shadows pytest; PATH is restored after the test.
        let _path = EnvGuard::set("PATH", &path);
        std::fs::set_permissions(
            ws.join("pytest"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let r = s.after_edit(&[ws.join("app/mod.py")]).await;
        assert_eq!(r[0].command, "pytest -q -- tests/test_mod.py");
        assert_eq!(r[0].findings[0].rule, "test:test_x");
    }

    #[tokio::test]
    async fn a_slow_sensor_times_out() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        let b = brief("## Commands\nlint: sleep 5\n");
        let s = Sensors::new(&b, &ws, Duration::from_millis(200));
        let r = s.after_edit(&[file]).await;
        assert!(r[0].timed_out);
        assert_eq!(r[0].findings[0].rule, "timeout");
    }

    #[tokio::test]
    async fn unknown_output_is_one_unparsed_finding_and_findings_are_capped() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        script(
            &ws,
            "odd.sh",
            "echo; echo 'something broke'; echo more; exit 2",
        );
        script(
            &ws,
            "many.sh",
            "i=1; while [ $i -le 30 ]; do echo \"a.py:$i:1: E501 long\"; i=$((i+1)); done; exit 1",
        );
        let b = brief("## Commands\nlint: sh odd.sh\ntypecheck: sh many.sh\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(20));
        let r = s.after_edit(&[file]).await;
        assert_eq!(r[0].findings.len(), 1);
        assert_eq!(r[0].findings[0].rule, "unparsed");
        assert_eq!(r[0].findings[0].message, "something broke");
        assert_eq!(r[1].findings.len(), 20);
        assert_eq!(r[1].more, 10);
    }

    #[tokio::test]
    async fn structure_rules_run_in_process() {
        let (_d, ws) = ws();
        put(
            &ws,
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\n",
        );
        let a = put(&ws, "crates/core/src/lib.rs", "use app::Thing;\n");
        let x = put(
            &ws,
            "crates/x/src/net.rs",
            "fn f() {}\nuse reqwest::Client;\n",
        );
        let v = put(&ws, "vendor/y.rs", "\n");
        let b = brief(
            "## Never touch\n- vendor/**\n## Structure\n- no-import: core -> app\n- boundary: crates/x/** may not use reqwest\n",
        );
        let s = Sensors::new(&b, &ws, Duration::from_secs(5));
        let r = s.after_edit(&[a, x, v]).await;
        assert_eq!(r.len(), 1);
        let rules: Vec<(&str, Option<u32>)> = r[0]
            .findings
            .iter()
            .map(|f| (f.rule.as_str(), f.line))
            .collect();
        assert_eq!(
            rules,
            vec![
                ("no-import", Some(1)),
                ("boundary", Some(2)),
                ("never-touch", None)
            ]
        );
        assert_eq!(r[0].command, "");
    }

    #[test]
    fn cargo_checks_get_json_output() {
        use govrun_sense::sensors::with_json;
        let j = |c: &str| with_json(govrun_sense::brief::split(c).unwrap()).join(" ");
        assert_eq!(
            j("cargo clippy --workspace -- -D warnings"),
            "cargo clippy --message-format json --workspace -- -D warnings"
        );
        assert_eq!(j("cargo check"), "cargo check --message-format json");
        assert_eq!(j("cargo test"), "cargo test");
        assert_eq!(
            j("cargo check --message-format short"),
            "cargo check --message-format short"
        );
    }

    #[tokio::test]
    async fn sensor_children_get_a_scrubbed_environment() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        script(&ws, "env.sh", "env; exit 3");
        // Set before any child of this test starts, removed after it.
        let _key = EnvGuard::set("ANTHROPIC_API_KEY", "sk-ant-api03-testtesttesttest");
        let b = brief("## Commands\nlint: sh env.sh\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(20));
        let r = s.after_edit(&[file]).await;
        let all = r[0].render();
        assert!(!all.contains("ANTHROPIC_API_KEY"), "{all}");
        assert!(!all.contains("sk-ant-"), "{all}");
    }

    #[tokio::test]
    async fn env_allow_names_pass_through_but_secrets_never() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        // Test-only variables, read by this test's child only.
        let _allowed = EnvGuard::set("GOVRUN_SENSE_ALLOWED", "yes-allowed");
        let _token = EnvGuard::set("GOVRUN_SENSE_TOKEN", "nope");
        script(
            &ws,
            "env2.sh",
            "echo \"a=${GOVRUN_SENSE_ALLOWED:-} t=${GOVRUN_SENSE_TOKEN:-}\"; exit 3",
        );
        let b = brief("## Commands\nlint: sh env2.sh\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(20)).with_env_allow(vec![
            "GOVRUN_SENSE_ALLOWED".into(),
            "GOVRUN_SENSE_TOKEN".into(),
        ]);
        let r = s.after_edit(&[file]).await;
        assert_eq!(r[0].findings[0].message, "a=yes-allowed t=");
    }

    #[tokio::test]
    async fn a_timeout_kills_the_whole_tree() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        script(&ws, "tree.sh", "sleep 30 & echo $! > grandchild.pid; wait");
        let b = brief("## Commands\nlint: sh tree.sh\n");
        let s = Sensors::new(&b, &ws, Duration::from_millis(500));
        let r = s.after_edit(&[file]).await;
        assert!(r[0].timed_out);
        let pid: i32 = std::fs::read_to_string(ws.join("grandchild.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Killed at once; reaped by init within a moment (seconds in a
        // container), and a zombie still answers signal 0.
        let mut alive = true;
        for _ in 0..100 {
            alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap()
                .success();
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive, "grandchild {pid} survived the timeout");
    }

    #[tokio::test]
    async fn a_missing_tool_is_not_run_and_never_counts() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.py", "x\n");
        let b = brief("## Commands\nlint: ruff-that-is-not-installed check\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(5));
        let mut l = IssueLedger::new();
        for t in 1..=3 {
            let r = s.after_edit(std::slice::from_ref(&file)).await;
            assert_eq!(r[0].findings[0].rule, "not-run");
            let (e, _) = l.observe(&r[0].findings, &[PathBuf::from("a.py")], t);
            assert!(e.is_empty());
        }
        assert!(l.rules.is_empty());
    }

    #[tokio::test]
    async fn secrets_in_output_are_redacted() {
        let (_d, ws) = ws();
        let file = put(&ws, "a.txt", "x\n");
        script(
            &ws,
            "t.sh",
            "echo 'test t ... FAILED'; echo \"thread 't' panicked at src/lib.rs:3:1:\"; echo 'key sk-ant-api03-abcdefghijklmnop leaked'; exit 101",
        );
        let b = brief("## Commands\ntest: sh t.sh\n");
        let s = Sensors::new(&b, &ws, Duration::from_secs(5));
        let r = s.after_edit(&[file]).await;
        let f = &r[0].findings[0];
        assert_eq!(f.rule, "test:t");
        assert!(!f.message.contains("sk-ant-"), "{}", f.message);
        assert!(f.message.contains("[redacted"), "{}", f.message);
        let c = correction(&r).unwrap();
        assert!(!c.contains("sk-ant-"), "{c}");
    }
}

#[test]
fn a_warning_in_an_untouched_file_counts_once_at_most() {
    let mut l = IssueLedger::new();
    let old = Finding {
        sensor: Sensor::Lint,
        rule: "clippy::needless_return".into(),
        file: Some(PathBuf::from("src/old.rs")),
        line: Some(9),
        message: "unneeded return".into(),
        hint: None,
    };
    for t in 1..=4 {
        let (e, _) = l.observe(
            std::slice::from_ref(&old),
            &[PathBuf::from("src/new.rs")],
            t,
        );
        assert!(e.is_empty(), "round {t}: {e:?}");
    }
    assert_eq!(l.rules["clippy::needless_return"].fires, 1);
    // The same rule in the edited file counts every round.
    let mut l = IssueLedger::new();
    let mut hit = old.clone();
    hit.file = Some(PathBuf::from("./src/new.rs"));
    for t in 1..=3 {
        l.observe(
            std::slice::from_ref(&hit),
            &[PathBuf::from("src/new.rs")],
            t,
        );
    }
    assert!(l.rules["clippy::needless_return"].paused);
}

#[test]
fn a_flickering_finding_counts_once_and_resume_remembers_it() {
    let warn = Finding {
        sensor: Sensor::Lint,
        rule: "clippy::x".into(),
        file: Some(PathBuf::from("src/old.rs")),
        line: Some(4),
        message: "m".into(),
        hint: None,
    };
    let other = finding("F401", "src/new.rs");
    let edited = [PathBuf::from("src/new.rs")];
    let mut l = IssueLedger::new();
    let mut log: Vec<IssueRecord> = Vec::new();
    // Present, gone, present, gone: one count, not two.
    for (t, present) in [(1, true), (2, false), (3, true), (4, false)] {
        let fs: Vec<Finding> = if present {
            vec![warn.clone()]
        } else {
            vec![other.clone()]
        };
        log.extend(l.observe(&fs, &edited, t).1);
    }
    assert_eq!(l.rules["clippy::x"].fires, 1);
    // A resume restores what was seen: the warning is still not new.
    let mut r = IssueLedger::restore(&log);
    assert_eq!(r.round, 4);
    r.observe(std::slice::from_ref(&warn), &edited, 5);
    assert_eq!(r.rules["clippy::x"].fires, 1);
    // After more than five rounds without it, it is new again.
    let mut l2 = IssueLedger::new();
    l2.observe(std::slice::from_ref(&warn), &edited, 1);
    for t in 2..=7 {
        l2.observe(std::slice::from_ref(&other), &edited, t);
    }
    l2.observe(std::slice::from_ref(&warn), &edited, 8);
    assert_eq!(l2.rules["clippy::x"].fires, 2);
}

#[test]
fn a_rule_that_only_changed_its_seen_list_still_writes_a_record() {
    let warn = Finding {
        sensor: Sensor::Lint,
        rule: "clippy::y".into(),
        file: Some(PathBuf::from("src/old.rs")),
        line: Some(2),
        message: "m".into(),
        hint: None,
    };
    let edited = [PathBuf::from("src/new.rs")];
    let mut l = IssueLedger::new();
    l.observe(std::slice::from_ref(&warn), &edited, 1);
    // Round 2: filtered out (seen, untouched file), but seen was refreshed.
    let (_, recs) = l.observe(std::slice::from_ref(&warn), &edited, 2);
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].rule, "clippy::y");
    assert_eq!(recs[0].issue.count, 0);
    assert_eq!(recs[0].state.seen[0].round, 2);
    let r = IssueLedger::restore(&recs);
    assert_eq!(r.rules["clippy::y"].seen, l.rules["clippy::y"].seen);
}
