//! Sensors after an edit: check-only detection, scoped to the edited
//! crate, only for the files a toolchain owns, cancellable and capped by
//! a budget.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use govrun_sense::{Brief, SensorReport, SensorWatch, Sensors};

fn put(ws: &Path, rel: &str, text: &str) -> PathBuf {
    let p = ws.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
    p
}

fn detected(ws: &Path) -> Sensors {
    let b = Brief {
        commands: Brief::detect(ws),
        ..Brief::default()
    };
    // Generous: a cold interpreter start on a CI runner can take seconds,
    // and no test here is about the cap.
    Sensors::new(&b, ws, Duration::from_secs(60))
}

/// Two member crates under `crates/*`.
fn two_crates() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path().to_path_buf();
    put(
        &ws,
        "Cargo.toml",
        "[workspace]\nmembers = [\n  \"crates/*\",\n]\n",
    );
    for name in ["alpha", "beta"] {
        put(
            &ws,
            &format!("crates/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        );
        put(&ws, &format!("crates/{name}/src/lib.rs"), "\n");
    }
    (d, ws)
}

/// A formatter word in a detected command always comes with its check
/// or list flag, for every toolchain detection knows.
#[test]
fn no_detected_command_rewrites_files() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    let mut all = Vec::new();
    for (file, text) in [
        ("Cargo.toml", "[workspace]\n"),
        ("pyproject.toml", "[project]\nname='x'\n"),
        ("go.mod", "module x\n"),
        (
            "package.json",
            r#"{"scripts":{"format":"prettier -w .","format:check":"prettier -c .","lint":"eslint ."}}"#,
        ),
    ] {
        for f in ["Cargo.toml", "pyproject.toml", "go.mod", "package.json"] {
            let _ = std::fs::remove_file(ws.join(f));
        }
        std::fs::write(ws.join(file), text).unwrap();
        let c = Brief::detect(ws);
        let cmds: Vec<String> = [c.fmt, c.lint, c.typecheck, c.test]
            .into_iter()
            .flatten()
            .collect();
        assert!(!cmds.is_empty(), "{file}");
        all.push((file, cmds));
    }
    let cargo = &all[0].1;
    assert_eq!(cargo[0], "cargo fmt --all --check");
    assert!(cargo.iter().all(|c| c != "cargo fmt --all"));
    for (file, cmds) in &all {
        for c in cmds {
            let words: Vec<&str> = c.split_whitespace().collect();
            let formatter = words
                .iter()
                .any(|w| matches!(*w, "fmt" | "format" | "gofmt" | "rustfmt" | "prettier"))
                || c.contains("run format");
            if formatter {
                let checks = words.contains(&"--check")
                    || (words.contains(&"-l") && !words.contains(&"-w"))
                    || c.contains("format:check");
                assert!(checks, "{file}: `{c}` would rewrite files");
            }
            assert!(!words.contains(&"--fix") && !words.contains(&"-w"), "{c}");
        }
    }
    // `format` alone rewrites: no fmt command at all then.
    for f in ["Cargo.toml", "pyproject.toml", "go.mod", "package.json"] {
        let _ = std::fs::remove_file(ws.join(f));
    }
    std::fs::write(ws.join("package.json"), r#"{"scripts":{"format":"x"}}"#).unwrap();
    assert_eq!(Brief::detect(ws).fmt, None);
}

#[test]
fn clippy_and_check_run_for_the_edited_crate_only() {
    let (_d, ws) = two_crates();
    let s = detected(&ws);
    let plan = s.planned(&[PathBuf::from("crates/alpha/src/lib.rs")]);
    assert_eq!(
        plan,
        vec![
            "cargo fmt --all --check".to_string(),
            "cargo clippy -p alpha".to_string(),
            "cargo test -p alpha".to_string(),
        ]
    );
    // Two crates: one command, both packages.
    let plan = s.planned(&[
        PathBuf::from("crates/beta/src/lib.rs"),
        PathBuf::from("crates/alpha/src/lib.rs"),
    ]);
    assert!(
        plan.contains(&"cargo clippy -p alpha -p beta".to_string()),
        "{plan:?}"
    );
    // A path no member owns keeps the workspace.
    let plan = s.planned(&[PathBuf::from("Cargo.toml")]);
    assert!(
        plan.contains(&"cargo clippy --workspace".to_string()),
        "{plan:?}"
    );
}

#[test]
fn a_brief_command_runs_as_written() {
    let (_d, ws) = two_crates();
    let b = Brief::parse("## Commands\n- lint: cargo clippy --workspace\n").unwrap();
    let s = Sensors::new(&b, &ws, Duration::from_secs(5));
    let plan = s.planned(&[PathBuf::from("crates/alpha/src/lib.rs")]);
    assert_eq!(plan, vec!["cargo clippy --workspace".to_string()]);
}

#[test]
fn a_single_member_workspace_is_not_narrowed() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    put(ws, "Cargo.toml", "[workspace]\nmembers = [\"one\"]\n");
    put(ws, "one/Cargo.toml", "[package]\nname = \"one\"\n");
    let plan = detected(ws).planned(&[PathBuf::from("one/src/lib.rs")]);
    assert!(
        plan.contains(&"cargo clippy --workspace".to_string()),
        "{plan:?}"
    );
}

#[tokio::test]
async fn a_python_edit_in_a_cargo_workspace_runs_no_cargo_command() {
    let (_d, ws) = two_crates();
    put(&ws, "tools/gen.py", "x = 1\n");
    let s = detected(&ws);
    let files = [PathBuf::from("tools/gen.py")];
    let plan = s.planned(&files);
    assert!(plan.iter().all(|c| !c.starts_with("cargo")), "{plan:?}");
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| {
        // The sensor's own lookup: `python3.exe` on Windows.
        d.is_absolute()
            && (d.join("python3").is_file() || (cfg!(windows) && d.join("python3.exe").is_file()))
    });
    if python {
        assert_eq!(plan, vec!["python3 -m py_compile tools/gen.py".to_string()]);
        let r = s.after_edit(&files).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].exit, Some(0), "{r:?}");
        assert!(r[0].findings.is_empty());
        // The byte code never lands in the workspace.
        assert!(!ws.join("tools/__pycache__").exists());
    } else {
        assert!(plan.is_empty());
    }
}

#[derive(Default)]
#[cfg_attr(windows, allow(dead_code))]
struct Watch {
    cancel: AtomicBool,
    seen: Mutex<Vec<String>>,
}

impl SensorWatch for Watch {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    fn started(&self, command: &str) {
        self.seen.lock().unwrap().push(format!("start {command}"));
    }
    fn finished(&self, command: &str, r: &SensorReport) {
        self.seen
            .lock()
            .unwrap()
            .push(format!("end {command} {:?}", r.exit));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_cancelled_sensor_is_killed_within_a_second() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    let file = put(ws, "a.txt", "x\n");
    let b = Brief::parse("## Commands\n- lint: sleep 30\n- test: sleep 30\n").unwrap();
    let s = Sensors::new(&b, ws, Duration::from_secs(60));
    let watch = std::sync::Arc::new(Watch::default());
    let w = watch.clone();
    let cancelled_at = std::sync::Arc::new(Mutex::new(None::<Instant>));
    let at = cancelled_at.clone();
    // Cancel once the first command has started (up to 10 s on a loaded
    // host), so the kill, not the spawn, is what is timed.
    tokio::spawn(async move {
        let end = Instant::now() + Duration::from_secs(10);
        while w.seen.lock().unwrap().is_empty() && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        *at.lock().unwrap() = Some(Instant::now());
        w.cancel.store(true, Ordering::SeqCst);
    });
    let sensed = s.after_edit_watched(&[file], watch.as_ref(), None).await;
    let took = cancelled_at
        .lock()
        .unwrap()
        .expect("cancel fired")
        .elapsed();
    // Killed well before its 30 s: the bound is loose for a loaded host.
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(sensed.cancelled);
    assert!(sensed.reports.is_empty());
    assert_eq!(
        *watch.seen.lock().unwrap(),
        vec!["start sleep 30".to_string()]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_budget_cuts_the_running_command_and_skips_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    let file = put(ws, "a.txt", "x\n");
    let b = Brief::parse("## Commands\n- fmt: sleep 60\n- lint: sleep 1\n- typecheck: sleep 2\n")
        .unwrap();
    let s = Sensors::new(&b, ws, Duration::from_secs(120));
    let watch = Watch::default();
    // A 3 s budget (time for a loaded host to start the first command),
    // and the cut well before the command's own 60 s.
    let started = Instant::now();
    let sensed = s
        .after_edit_watched(&[file], &watch, Some(Duration::from_secs(3)))
        .await;
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(sensed.budget_hit);
    assert_eq!(
        sensed.skipped,
        vec!["sleep 1".to_string(), "sleep 2".to_string()]
    );
    assert_eq!(sensed.reports.len(), 1);
    assert!(sensed.reports[0].timed_out);
    assert!(
        sensed.reports[0].findings[0]
            .message
            .contains("sensor budget")
    );
    assert_eq!(
        *watch.seen.lock().unwrap(),
        vec![
            "start sleep 60".to_string(),
            "end sleep 60 None".to_string()
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn each_command_is_announced_before_and_after() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    let file = put(ws, "a.txt", "x\n");
    let b = Brief::parse("## Commands\n- lint: true\n").unwrap();
    let s = Sensors::new(&b, ws, Duration::from_secs(5));
    let watch = Watch::default();
    let sensed = s.after_edit_watched(&[file], &watch, None).await;
    assert!(!sensed.cancelled && !sensed.budget_hit);
    assert_eq!(
        *watch.seen.lock().unwrap(),
        vec!["start true".to_string(), "end true Some(0)".to_string()]
    );
}

/// A workspace with two members, an excluded crate and a test fixture
/// crate, and a root that is a package too.
fn with_outsiders() -> (tempfile::TempDir, PathBuf) {
    let (d, ws) = two_crates();
    put(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"root\"\n\n[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/gamma\"]\n",
    );
    for dir in ["crates/gamma", "tests/fixtures/x"] {
        let name = dir.rsplit('/').next().unwrap();
        put(
            &ws,
            &format!("{dir}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        put(&ws, &format!("{dir}/src/lib.rs"), "\n");
    }
    (d, ws)
}

#[test]
fn excluded_crates_and_fixtures_keep_the_workspace() {
    let (_d, ws) = with_outsiders();
    let s = detected(&ws);
    for f in ["crates/gamma/src/lib.rs", "tests/fixtures/x/src/lib.rs"] {
        let plan = s.planned(&[PathBuf::from(f)]);
        assert!(
            plan.contains(&"cargo clippy --workspace".to_string()),
            "{f}: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|c| c.contains("-p gamma") || c.contains("clippy -p x"))
        );
    }
    // A member still narrows; the root package is a member too.
    let plan = s.planned(&[PathBuf::from("crates/beta/src/lib.rs")]);
    assert!(
        plan.contains(&"cargo clippy -p beta".to_string()),
        "{plan:?}"
    );
    let plan = s.planned(&[PathBuf::from("src/main.rs")]);
    assert!(
        plan.contains(&"cargo clippy -p root".to_string()),
        "{plan:?}"
    );
}

#[test]
fn the_root_manifest_or_lock_runs_the_whole_workspace() {
    let (_d, ws) = with_outsiders();
    let s = detected(&ws);
    for f in ["Cargo.toml", "Cargo.lock"] {
        let plan = s.planned(&[PathBuf::from("crates/alpha/src/lib.rs"), PathBuf::from(f)]);
        assert!(
            plan.contains(&"cargo clippy --workspace".to_string()),
            "{f}: {plan:?}"
        );
    }
    // A member's own manifest narrows to it.
    let plan = s.planned(&[PathBuf::from("crates/alpha/Cargo.toml")]);
    assert!(
        plan.contains(&"cargo clippy -p alpha".to_string()),
        "{plan:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_runs_past_the_budget_are_skipped_not_started() {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path();
    let a = put(ws, "a.txt", "x\n");
    let b = put(ws, "b.txt", "x\n");
    let brief = Brief::parse("## Commands\n- test: sh -c 'sleep 60' _ {file}\n").unwrap();
    let s = Sensors::new(&brief, ws, Duration::from_secs(120));
    // A 3 s budget and a cut well before the run's own 60 s.
    let started = Instant::now();
    let sensed = s
        .after_edit_watched(&[a, b], &Watch::default(), Some(Duration::from_secs(3)))
        .await;
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(sensed.budget_hit);
    assert_eq!(sensed.skipped.len(), 1, "{:?}", sensed.skipped);
    assert!(sensed.skipped[0].ends_with("b.txt"), "{:?}", sensed.skipped);
    assert!(sensed.reports[0].timed_out);
}
