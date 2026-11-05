//! The brief's edges: writes never go through a linked `.govrun`, command
//! comments, coverage that checks content, `/gc` edits that respect
//! comments and fences, and the brief problems `doctor` prints.

use std::path::Path;

use govrun_sense::brief::strip_comment;
use govrun_sense::coverage::{Coverage, Item, pyproject_declares};
use govrun_sense::drift::{DriftProposal, apply};
use govrun_sense::templates::{after_init, brief};
use govrun_sense::{Brief, brief_problems};

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

fn cov(ws: &Path) -> Coverage {
    Coverage::of_with(ws, &|_| true)
}

fn ticked(c: &Coverage, item: Item) -> bool {
    c.items.contains(&(item, true))
}

#[cfg(unix)]
fn entries(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    v.sort();
    v
}

// 1  A symlinked `.govrun`.

#[cfg(unix)]
#[test]
fn a_linked_govrun_folder_is_refused_by_apply_and_write_brief() {
    let ws = tempfile::tempdir().unwrap();
    write(ws.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    let outside = tempfile::tempdir().unwrap();
    let body = "## Rules\n- keep diffs small\n";
    write(outside.path(), "brief.md", body);
    std::os::unix::fs::symlink(outside.path(), ws.path().join(".govrun")).unwrap();

    let e = apply(
        ws.path(),
        &DriftProposal::EditBriefLine {
            old: "- keep diffs small".into(),
            new: None,
        },
    )
    .unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    let e = apply(
        ws.path(),
        &DriftProposal::AddBriefLine {
            section: "Rules".into(),
            line: "- more".into(),
        },
    )
    .unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");

    // `init`'s template write (write_brief) through `after_init`.
    let lines = vec!["wrote .govrun/brief.md".to_string()];
    assert!(after_init(ws.path(), &lines, false, "GovRun").is_err());
    assert!(after_init(ws.path(), &[], true, "GovRun").is_err());

    // Nothing was written: the target is unchanged and no temp file landed.
    assert_eq!(read(outside.path(), "brief.md"), body);
    assert_eq!(entries(outside.path()), vec!["brief.md".to_string()]);
}

#[test]
fn write_brief_makes_a_missing_govrun_folder() {
    let ws = tempfile::tempdir().unwrap();
    write(ws.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    after_init(ws.path(), &[], true, "GovRun").unwrap();
    assert_eq!(
        read(ws.path(), ".govrun/brief.md"),
        brief(ws.path(), "GovRun")
    );
}

// 2  Trailing `#` comments on commands.

#[test]
fn an_unquoted_trailing_comment_is_stripped_from_a_command() {
    let b = Brief::parse(
        "## Commands\n- test: cargo test # the fast set\nlint: cargo clippy   #fast\n- fmt: # nothing yet\n",
    )
    .unwrap();
    assert_eq!(b.commands.test.as_deref(), Some("cargo test"));
    assert_eq!(b.commands.lint.as_deref(), Some("cargo clippy"));
    // A command that is only a comment is an empty placeholder.
    assert_eq!(b.commands.fmt, None);
    assert!(b.warnings.is_empty(), "{:?}", b.warnings);
    assert_eq!(
        govrun_sense::brief::split(b.commands.test.as_deref().unwrap()).unwrap(),
        vec!["cargo", "test"]
    );
}

#[test]
fn a_hash_inside_quotes_or_a_word_stays() {
    let b = Brief::parse(
        "## Commands\n- test: pytest -k \"not #slow\" # comment\n- lint: sh -c 'echo #1' #x\n- fmt: gofmt a#b\n",
    )
    .unwrap();
    assert_eq!(b.commands.test.as_deref(), Some("pytest -k \"not #slow\""));
    assert_eq!(b.commands.lint.as_deref(), Some("sh -c 'echo #1'"));
    assert_eq!(b.commands.fmt.as_deref(), Some("gofmt a#b"));
    assert_eq!(
        govrun_sense::brief::split(b.commands.test.as_deref().unwrap()).unwrap(),
        vec!["pytest", "-k", "not #slow"]
    );
    assert_eq!(strip_comment("echo \\#1 # c"), "echo \\#1");
    assert_eq!(
        strip_comment("echo \"a\\\" # b\" # c"),
        "echo \"a\\\" # b\""
    );
}

// 3  Coverage checks content, not presence.

#[test]
fn an_empty_template_or_a_broken_brief_does_not_tick() {
    let ws = tempfile::tempdir().unwrap();
    write(ws.path(), "Cargo.toml", "[package]\nname = \"x\"\n");
    // The empty template (as `init` writes it).
    write(ws.path(), ".govrun/brief.md", &brief(ws.path(), "GovRun"));
    assert!(!ticked(&cov(ws.path()), Item::Brief));
    // A brief that does not parse.
    write(
        ws.path(),
        ".govrun/brief.md",
        "## Goal\nShip it.\n## Options\ncheck-first: maybe\n",
    );
    assert!(!ticked(&cov(ws.path()), Item::Brief));
    // A goal written into the template ticks.
    let filled =
        brief(ws.path(), "GovRun").replace("## Goal\n", "## Goal\n\nA parser for briefs.\n");
    write(ws.path(), ".govrun/brief.md", &filled);
    assert!(ticked(&cov(ws.path()), Item::Brief));
}

#[test]
fn an_empty_or_non_executable_hook_folder_does_not_tick() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join(".husky")).unwrap();
    std::fs::create_dir_all(ws.path().join(".githooks")).unwrap();
    assert!(!ticked(&cov(ws.path()), Item::Hooks));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A hook file without an execute bit never runs.
        write(ws.path(), ".husky/pre-commit", "npx lint-staged\n");
        let hook = ws.path().join(".husky/pre-commit");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!ticked(&cov(ws.path()), Item::Hooks));
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ticked(&cov(ws.path()), Item::Hooks));
    }
    #[cfg(not(unix))]
    {
        write(ws.path(), ".githooks/pre-commit", "cargo fmt --check\n");
        assert!(ticked(&cov(ws.path()), Item::Hooks));
    }
}

#[test]
fn the_type_check_lookup_needs_a_real_pyproject_key() {
    let ws = tempfile::tempdir().unwrap();
    // mypy named only in a description, a comment and a longer name.
    write(
        ws.path(),
        "pyproject.toml",
        "[project]\nname = \"x\"\ndescription = \"not checked by mypy\"\ndependencies = [\"mypy-boto3-s3\"]\n# mypy later\n",
    );
    let c = Coverage::of_with(ws.path(), &|_| false);
    assert!(!ticked(&c, Item::TypeCheck));

    let text = |t: &str| pyproject_declares(t, "mypy");
    assert!(text("[tool.mypy]\nstrict = true\n"));
    assert!(text("[tool.mypy.overrides]\nx = 1\n"));
    assert!(text(
        "[project.optional-dependencies]\ndev = [\n  \"pytest\",\n  \"mypy>=1.8\",\n]\n"
    ));
    assert!(text("[project]\ndependencies = [\"Mypy==1.0\"]\n"));
    assert!(text("[dependency-groups]\ndev = [\"mypy\"]\n"));
    assert!(text(
        "[tool.poetry.group.dev.dependencies]\nmypy = \"^1\"\n"
    ));
    assert!(!text("[tool.mypyc]\nx = 1\n"));
    assert!(!text("[project]\ndescription = \"mypy\"\n"));
    assert!(!text(
        "[project.optional-dependencies]\ndev = [\"pytest\"] # mypy\n"
    ));
    assert!(!text("[tool.ruff]\nextend-select = [\"mypy\"]\n"));

    // Declared for real: the detected `mypy .` counts without PATH.
    write(
        ws.path(),
        "pyproject.toml",
        "[project]\nname = \"x\"\n[tool.mypy]\nstrict = true\n",
    );
    let c = Coverage::of_with(ws.path(), &|_| false);
    assert!(ticked(&c, Item::TypeCheck));
}

// 4  `/gc` edits respect comments, fences and the bare form.

#[test]
fn a_sensor_named_only_inside_a_fence_or_comment_is_not_removed() {
    let ws = tempfile::tempdir().unwrap();
    let body = "## Commands\n```\n- lint: cargo clippy\n```\n<!--\n- lint: other\n-->\n- test: cargo test\n";
    write(ws.path(), ".govrun/brief.md", body);
    let changed = apply(
        ws.path(),
        &DriftProposal::RemoveSensor {
            sensor: "lint".into(),
        },
    )
    .unwrap();
    assert!(!changed);
    assert_eq!(read(ws.path(), ".govrun/brief.md"), body);
    // A `## Commands` heading inside a fence opens no section.
    let body = "## Rules\n```\n## Commands\n- test: cargo test\n```\n";
    write(ws.path(), ".govrun/brief.md", body);
    assert!(
        !apply(
            ws.path(),
            &DriftProposal::RemoveSensor {
                sensor: "test".into()
            }
        )
        .unwrap()
    );
}

#[test]
fn a_bare_sensor_line_is_removed() {
    let ws = tempfile::tempdir().unwrap();
    write(
        ws.path(),
        ".govrun/brief.md",
        "## Commands\nfmt: cargo fmt\ntest: cargo test\n* `lint: cargo clippy`\n",
    );
    for sensor in ["test", "lint"] {
        assert!(
            apply(
                ws.path(),
                &DriftProposal::RemoveSensor {
                    sensor: sensor.into()
                }
            )
            .unwrap()
        );
    }
    assert_eq!(
        read(ws.path(), ".govrun/brief.md"),
        "## Commands\nfmt: cargo fmt\n"
    );
}

#[test]
fn an_added_line_never_lands_inside_a_fence_or_comment() {
    let ws = tempfile::tempdir().unwrap();
    let add = |ws: &Path| {
        apply(
            ws,
            &DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: "- new rule".into(),
            },
        )
        .unwrap()
    };
    // The only `## Rules` heading is inside a fence: a real section is
    // appended after the fence closes.
    write(
        ws.path(),
        ".govrun/brief.md",
        "## Goal\nx\n```\n## Rules\n- fenced\n```\n",
    );
    assert!(add(ws.path()));
    let out = read(ws.path(), ".govrun/brief.md");
    assert_eq!(
        out,
        "## Goal\nx\n```\n## Rules\n- fenced\n```\n\n## Rules\n\n- new rule\n"
    );
    assert_eq!(
        Brief::parse(&out).unwrap().rules,
        vec!["new rule".to_string()]
    );

    // A section ending in a fence: the line goes after the closing fence.
    write(
        ws.path(),
        ".govrun/brief.md",
        "## Rules\n- one\n```\nexample\n```\n## Commands\n",
    );
    assert!(add(ws.path()));
    assert_eq!(
        read(ws.path(), ".govrun/brief.md"),
        "## Rules\n- one\n```\nexample\n```\n- new rule\n## Commands\n"
    );

    // A section whose fence never closes: the line goes before it.
    write(ws.path(), ".govrun/brief.md", "## Rules\n```\n- in fence\n");
    assert!(add(ws.path()));
    assert_eq!(
        read(ws.path(), ".govrun/brief.md"),
        "## Rules\n- new rule\n```\n- in fence\n"
    );

    // No live Rules section and an open fence at the end: refused.
    let body = "## Goal\nx\n```\n## Rules\n";
    write(ws.path(), ".govrun/brief.md", body);
    assert!(!add(ws.path()));
    assert_eq!(read(ws.path(), ".govrun/brief.md"), body);
}

#[test]
fn an_added_line_is_secret_redacted() {
    let ws = tempfile::tempdir().unwrap();
    write(ws.path(), ".govrun/brief.md", "## Rules\n- one\n");
    let secret = format!("sk-ant-api03-{}", "Q".repeat(30));
    assert!(
        apply(
            ws.path(),
            &DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: format!("- never paste {secret}"),
            },
        )
        .unwrap()
    );
    let out = read(ws.path(), ".govrun/brief.md");
    assert!(!out.contains(&secret), "{out}");
    assert!(out.contains("- never paste"), "{out}");
}

// 5  Brief problems for `doctor`.

#[test]
fn brief_problems_name_parse_errors_dropped_commands_sections_and_check_first() {
    let ws = tempfile::tempdir().unwrap();
    assert!(
        brief_problems(ws.path()).is_empty(),
        "no brief, no problems"
    );

    write(
        ws.path(),
        ".govrun/brief.md",
        "## Goal\nx\n## Commands\n- test: cargo test && echo ok\n- deploy: make\n## Notes\nfree\n## Options\ncheck-first: true\n",
    );
    let p = brief_problems(ws.path());
    assert_eq!(p.len(), 4, "{p:#?}");
    assert!(
        p[0].starts_with("command dropped · .govrun/brief.md line 4:"),
        "{p:#?}"
    );
    assert!(p[0].contains("shell operator"), "{p:#?}");
    assert!(
        p[1].contains("line 5") && p[1].contains("unknown command name"),
        "{p:#?}"
    );
    assert!(p[2].starts_with("unknown section `## Notes`"), "{p:#?}");
    assert!(p[3].starts_with("check-first: on"), "{p:#?}");

    write(
        ws.path(),
        ".govrun/brief.md",
        "## Goal\nx\n## Options\ncheck-first: maybe\n",
    );
    let p = brief_problems(ws.path());
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(
        p[0].starts_with("does not parse · .govrun/brief.md line 4: expected true or false"),
        "{p:#?}"
    );

    write(ws.path(), ".govrun/brief.md", "## Goal\nx\n");
    assert_eq!(
        brief_problems(ws.path()),
        vec!["check-first: off".to_string()]
    );
}

#[cfg(unix)]
#[test]
fn a_brief_behind_a_linked_govrun_or_over_the_cap_is_ignored_and_named() {
    use govrun_sense::checks::BRIEF_MAX_BYTES;
    // Through a link: load ignores it, doctor names the link.
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "brief.md", "## Goal\nx\n");
    std::os::unix::fs::symlink(outside.path(), ws.path().join(".govrun")).unwrap();
    assert!(Brief::load(ws.path()).unwrap().is_none());
    let p = brief_problems(ws.path());
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("is a link"), "{p:#?}");

    // Over the cap: load ignores it, doctor names the size, and no more than
    // the cap is ever read.
    let ws = tempfile::tempdir().unwrap();
    let big = format!("## Goal\n{}\n", "x".repeat(BRIEF_MAX_BYTES as usize + 10));
    write(ws.path(), ".govrun/brief.md", &big);
    assert!(Brief::load(ws.path()).unwrap().is_none());
    let p = brief_problems(ws.path());
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].contains("over the 256 KiB cap"), "{p:#?}");

    // At the cap it still loads.
    let fits = format!("## Goal\n{}\n", "x".repeat(1000));
    write(ws.path(), ".govrun/brief.md", &fits);
    assert!(Brief::load(ws.path()).unwrap().is_some());
}
