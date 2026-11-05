//! The gate's floor check on a `remember` call, through the
//! intent the tool gives (the gate's own floor input): the journal passes
//! only where it really is.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use govrun_govern::floor::{Category, MEMORY_JOURNAL};
use govrun_govern::{Gate, Mode, Policy, VecSink};
use govrun_tools::{Intent, ToolKind};
use serde_json::json;
use uuid::Uuid;

fn gate(ws: &Path) -> Gate {
    Gate::new(
        Policy::default(),
        Mode::Enforce,
        ws,
        Uuid::new_v4(),
        Box::new(Arc::new(VecSink::default())),
    )
    .with_floor_homes(vec![PathBuf::from("/govrun-home-for-tests")])
    .with_user_home(Some(PathBuf::from("/home/tester")))
}

fn remember(path: PathBuf) -> Intent {
    Intent {
        kind: ToolKind::Remember,
        paths: vec![path],
        writes: true,
        network: None,
        shape: None,
        summary: "remember · gotcha · \"x\"".into(),
    }
}

fn hit(ws: &Path, path: PathBuf) -> Option<Category> {
    let input = json!({"kind": "gotcha", "text": "x"});
    gate(ws)
        .floor_check(&remember(path), &input)
        .map(|h| h.category())
}

fn new_ws() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let ws = d.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    (d, ws)
}

#[test]
fn the_journal_passes_and_any_other_path_is_policy_tamper() {
    let (_d, ws) = new_ws();
    // Not there yet, then there.
    assert_eq!(hit(&ws, ws.join(MEMORY_JOURNAL)), None);
    std::fs::create_dir_all(ws.join(".govrun/memory")).unwrap();
    std::fs::write(ws.join(MEMORY_JOURNAL), "").unwrap();
    assert_eq!(hit(&ws, ws.join(MEMORY_JOURNAL)), None);
    for other in [
        ".govrun/policy.toml",
        ".govrun/memory/digest.md",
        "src/main.rs",
    ] {
        assert_eq!(
            hit(&ws, ws.join(other)),
            Some(Category::PolicyTamper),
            "{other}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_linked_or_hard_linked_journal_or_folder_is_refused() {
    use std::os::unix::fs::symlink;
    // A hard link: the append would also change the other name.
    let (d, ws) = new_ws();
    std::fs::create_dir_all(ws.join(".govrun/memory")).unwrap();
    let other = d.path().join("other.txt");
    std::fs::write(&other, "").unwrap();
    std::fs::hard_link(&other, ws.join(MEMORY_JOURNAL)).unwrap();
    assert_eq!(
        hit(&ws, ws.join(MEMORY_JOURNAL)),
        Some(Category::PolicyTamper)
    );

    // The journal is not there yet and its folder is a link elsewhere.
    let (d, ws) = new_ws();
    let away = d.path().join("away");
    std::fs::create_dir_all(&away).unwrap();
    std::fs::create_dir_all(ws.join(".govrun")).unwrap();
    symlink(&away, ws.join(".govrun/memory")).unwrap();
    assert_eq!(
        hit(&ws, ws.join(MEMORY_JOURNAL)),
        Some(Category::PolicyTamper)
    );

    // `.govrun` itself is a link and nothing below it exists yet.
    let (d, ws) = new_ws();
    let away = d.path().join("away2");
    std::fs::create_dir_all(&away).unwrap();
    symlink(&away, ws.join(".govrun")).unwrap();
    assert_eq!(
        hit(&ws, ws.join(MEMORY_JOURNAL)),
        Some(Category::PolicyTamper)
    );

    // The journal file is a link to a file outside.
    let (d, ws) = new_ws();
    std::fs::create_dir_all(ws.join(".govrun/memory")).unwrap();
    let target = d.path().join("t.txt");
    std::fs::write(&target, "").unwrap();
    symlink(&target, ws.join(MEMORY_JOURNAL)).unwrap();
    assert_eq!(
        hit(&ws, ws.join(MEMORY_JOURNAL)),
        Some(Category::PolicyTamper)
    );
}
