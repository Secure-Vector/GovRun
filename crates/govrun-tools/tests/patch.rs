//! `patch`, several edits as one change: all or nothing, one
//! checkpoint group, one `/undo`.

mod common;

use std::sync::Arc;

use common::{call, setup, write};
use govrun_tools::checkpoint::Checkpoints;
use govrun_tools::{ToolError, ToolKind};
use serde_json::json;

fn keep(tb: &govrun_tools::Toolbox, dir: &std::path::Path) -> Arc<Checkpoints> {
    let store = Arc::new(Checkpoints::new(dir, "s1"));
    tb.fence().set_checkpoints(store.clone());
    store
}

fn read(dir: &std::path::Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

#[tokio::test]
async fn a_patch_writes_every_entry_or_nothing() {
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "fn a() {}\nfn b() {}\n");
    write(dir.path(), "b.rs", "use a;\r\nlet x = a();\r\n");
    let c = call(
        "patch",
        json!({"edits": [
            {"path": "a.rs", "old": "fn a()", "new": "fn alpha()"},
            {"path": "a.rs", "old": "fn b()", "new": "fn beta()"},
            {"path": "b.rs", "old": "a();", "new": "alpha();"},
            {"path": "new/c.rs", "content": "pub fn c() {}\n"},
        ], "note": "rename a"}),
    );
    let intent = tb.intent(&c).unwrap();
    assert_eq!(intent.kind, ToolKind::Patch);
    assert!(intent.writes);
    assert_eq!(intent.paths.len(), 3);
    assert_eq!(intent.summary, "patch · 3 files · rename a");
    let out = tb.run(&c).await.unwrap();
    assert_eq!(read(dir.path(), "a.rs"), "fn alpha() {}\nfn beta() {}\n");
    // The CRLF file keeps its line ends.
    assert_eq!(read(dir.path(), "b.rs"), "use a;\r\nlet x = alpha();\r\n");
    assert_eq!(read(dir.path(), "new/c.rs"), "pub fn c() {}\n");
    assert_eq!(out.files_touched.len(), 3);
    assert!(out.summary.starts_with("patch · 3 files · rename a"));
    assert!(out.text.contains("new/c.rs · created"), "{}", out.text);
    let change = out.change.unwrap();
    assert!(change.diff.contains(&"@@ a.rs".to_string()));
}

#[tokio::test]
async fn a_patch_with_one_bad_entry_changes_no_file_and_names_the_entry() {
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "one\ntwo\n");
    write(dir.path(), "b.rs", "x\nx\n");
    let store = keep(&tb, dir.path());
    let cases = [
        // No match.
        (
            json!({"edits": [
                {"path": "a.rs", "old": "one", "new": "1"},
                {"path": "b.rs", "old": "nothing here", "new": "y"},
            ]}),
            "entry 2",
        ),
        // Ambiguous.
        (
            json!({"edits": [
                {"path": "a.rs", "old": "one", "new": "1"},
                {"path": "new.rs", "content": "made"},
                {"path": "b.rs", "old": "x", "new": "y"},
            ]}),
            "entry 3",
        ),
        // An edit of a file that does not exist.
        (
            json!({"edits": [
                {"path": "a.rs", "old": "one", "new": "1"},
                {"path": "missing.rs", "old": "a", "new": "b"},
            ]}),
            "entry 2",
        ),
        // A mixed entry.
        (
            json!({"edits": [
                {"path": "a.rs", "old": "one", "new": "1", "content": "x"},
            ]}),
            "entry 1",
        ),
    ];
    for (input, entry) in cases {
        let err = tb.run(&call("patch", input)).await.unwrap_err().to_string();
        assert!(err.contains(entry), "{err}");
        assert!(err.contains("not applied"), "{err}");
        assert_eq!(read(dir.path(), "a.rs"), "one\ntwo\n");
        assert_eq!(read(dir.path(), "b.rs"), "x\nx\n");
        assert!(!dir.path().join("new.rs").exists());
    }
    // Outside the fence: refused before anything runs.
    let err = tb
        .run(&call(
            "patch",
            json!({"edits": [
                {"path": "a.rs", "old": "one", "new": "1"},
                {"path": "../outside.rs", "content": "x"},
            ]}),
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Fence(_)), "{err}");
    assert_eq!(read(dir.path(), "a.rs"), "one\ntwo\n");
    // Nothing was kept for the refused patches.
    assert!(store.list().is_empty());
}

#[tokio::test]
async fn one_checkpoint_group_undoes_the_whole_patch() {
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "a\n");
    write(dir.path(), "b.rs", "b\n");
    write(dir.path(), "gone.rs", "bye\n");
    let store = keep(&tb, dir.path());
    // One plain edit first: its own entry.
    tb.run(&call(
        "edit",
        json!({"path": "a.rs", "old": "a", "new": "a0"}),
    ))
    .await
    .unwrap();
    let out = tb
        .run(&call(
            "patch",
            json!({"edits": [
                {"path": "a.rs", "old": "a0", "new": "a1"},
                {"path": "b.rs", "content": "b1\n"},
                {"path": "c.rs", "content": "c1\n"},
                {"path": "gone.rs", "delete": true},
            ]}),
        ))
        .await
        .unwrap();
    let group = out.change.unwrap().checkpoint.expect("group");
    let list = store.list();
    assert_eq!(list.len(), 5);
    assert!(list[1..].iter().all(|c| c.group == Some(group)));
    assert_eq!(list[0].group, None);
    // The newest change is the whole patch.
    let newest = store.pick(None).unwrap();
    assert_eq!(newest.group, Some(group));
    let members = store.members(&newest);
    assert_eq!(members.len(), 4);
    // `/undo 2` is the plain edit before it.
    assert_eq!(store.pick(Some(2)).unwrap().n, list[0].n);
    let fence = tb.fence();
    let mut undo_group = None;
    for m in &members {
        assert!(!store.changed_since(m));
        store.verify(m, fence).unwrap();
        store.restore_in(m, fence, &mut undo_group).unwrap();
    }
    assert_eq!(read(dir.path(), "a.rs"), "a0\n");
    assert_eq!(read(dir.path(), "b.rs"), "b\n");
    assert!(!dir.path().join("c.rs").exists());
    assert_eq!(read(dir.path(), "gone.rs"), "bye\n");
    // The undo's own checkpoints are one group too: `u1` takes it back.
    let u1 = store.pick_undo(1).unwrap();
    assert_eq!(store.members(&u1).len(), 4);
    assert!(store.pick_undo(2).is_err());
    // Next newest change is the plain edit.
    assert_eq!(store.pick(None).unwrap().n, list[0].n);
}

#[tokio::test]
async fn delete_entries_remove_files_inside_the_fence_only() {
    let (dir, tb) = setup();
    write(dir.path(), "old.txt", "x\n");
    write(dir.path(), "folder/inner.txt", "y\n");
    let store = keep(&tb, dir.path());
    tb.run(&call(
        "patch",
        json!({"edits": [{"path": "old.txt", "delete": true}]}),
    ))
    .await
    .unwrap();
    assert!(!dir.path().join("old.txt").exists());
    assert_eq!(store.list().len(), 1);
    // A folder is never deleted.
    let err = tb
        .run(&call(
            "patch",
            json!({"edits": [{"path": "folder", "delete": true}]}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("is a folder"), "{err}");
    assert!(dir.path().join("folder/inner.txt").exists());
    // Outside the fence, and inside .git: refused.
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("o.txt"), "keep").unwrap();
    let path = outside.path().join("o.txt").display().to_string();
    assert!(
        tb.run(&call(
            "patch",
            json!({"edits": [{"path": path, "delete": true}]})
        ))
        .await
        .is_err()
    );
    assert!(outside.path().join("o.txt").exists());
    write(dir.path(), ".git/config", "[core]\n");
    assert!(
        tb.run(&call(
            "patch",
            json!({"edits": [{"path": ".git/config", "delete": true}]})
        ))
        .await
        .is_err()
    );
    assert!(dir.path().join(".git/config").exists());
    // A delete of a missing file names the entry.
    let err = tb
        .run(&call(
            "patch",
            json!({"edits": [{"path": "nope.txt", "delete": true}]}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("entry 1"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_write_failure_midway_restores_the_written_files() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "a\n");
    write(dir.path(), "locked/b.rs", "b\n");
    let store = keep(&tb, dir.path());
    let locked = dir.path().join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    // A folder that refuses new files cannot fail as root: skip there.
    if std::fs::write(locked.join("probe"), "x").is_ok() {
        let _ = std::fs::remove_file(locked.join("probe"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let result = tb
        .run(&call(
            "patch",
            json!({"edits": [
                {"path": "a.rs", "old": "a", "new": "a1"},
                {"path": "new.rs", "content": "n\n"},
                {"path": "locked/b.rs", "old": "b", "new": "b1"},
            ]}),
        ))
        .await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = result.unwrap_err().to_string();
    assert!(err.contains("locked/b.rs"), "{err}");
    assert!(err.contains("no file changed"), "{err}");
    assert_eq!(read(dir.path(), "a.rs"), "a\n");
    assert!(!dir.path().join("new.rs").exists());
    assert_eq!(read(dir.path(), "locked/b.rs"), "b\n");
    // The checkpoints of a patch that did not happen are dropped.
    assert!(store.list().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_swapped_for_a_link_stops_the_delete_and_the_roll_back() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, tb) = setup();
    let ws = dir.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.txt"), "keep").unwrap();
    std::fs::write(outside.path().join("a.txt"), "keep").unwrap();
    write(&ws, "sub/x.txt", "x\n");
    write(&ws, "d/a.txt", "a\n");
    write(&ws, "locked/b.txt", "b\n");
    let _store = keep(&tb, &ws);
    // Before `sub/x.txt` is removed, or before the write that fails, the
    // folder is swapped for a link to a folder outside.
    let (w, out) = (ws.clone(), outside.path().to_path_buf());
    govrun_tools::tools::patch::on_before_write(move |p| {
        let swap = |name: &str| {
            let f = w.join(name);
            let _ = std::fs::rename(&f, w.join(format!("{name}.moved")));
            let _ = std::os::unix::fs::symlink(&out, &f);
        };
        if p == w.join("sub/x.txt") {
            swap("sub");
        }
        if p == w.join("locked/b.txt") {
            swap("d");
        }
    });
    let err = tb
        .run(&call(
            "patch",
            json!({"edits": [{"path": "sub/x.txt", "delete": true}]}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("path changed"), "{err}");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("x.txt")).unwrap(),
        "keep"
    );
    // The roll-back of `d/a.txt` meets the link too: refused, outside kept.
    let locked = ws.join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), "x").is_ok() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let r = tb
        .run(&call(
            "patch",
            json!({"edits": [
                {"path": "d/a.txt", "old": "a", "new": "a1"},
                {"path": "locked/b.txt", "old": "b", "new": "b1"},
            ]}),
        ))
        .await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = r.unwrap_err().to_string();
    assert!(err.contains("could not be put back"), "{err}");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("a.txt")).unwrap(),
        "keep"
    );
}
