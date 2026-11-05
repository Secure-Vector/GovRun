//! Checkpoints and diffs from the edit and write tools, and the folders
//! the user adds with `/add-dir`.

mod common;

use std::sync::Arc;

use common::{call, setup, write};
use govrun_tools::FenceError;
use govrun_tools::checkpoint::Checkpoints;
use serde_json::json;

fn keep(tb: &govrun_tools::Toolbox, dir: &std::path::Path) -> Arc<Checkpoints> {
    let store = Arc::new(Checkpoints::new(dir, "s1"));
    tb.fence().set_checkpoints(store.clone());
    store
}

#[tokio::test]
async fn an_edit_keeps_its_pre_image_and_carries_a_diff() {
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "one\ntwo\nthree\n");
    let store = keep(&tb, dir.path());
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "a.rs", "old": "two", "new": "2"}),
        ))
        .await
        .unwrap();
    let c = out.change.expect("change");
    assert_eq!(c.checkpoint, Some(1));
    assert_eq!(c.diff, vec!["@@ line 2", "-two", "+2"]);
    let list = store.list();
    assert_eq!(list.len(), 1);
    assert!(list[0].existed);
    let kept = std::fs::read(store.dir().join("1-a.rs")).unwrap();
    assert_eq!(kept, b"one\ntwo\nthree\n");
}

#[tokio::test]
async fn a_write_keeps_an_existing_file_and_marks_a_new_one() {
    let (dir, tb) = setup();
    write(dir.path(), "old.txt", "before\n");
    let store = keep(&tb, dir.path());
    tb.run(&call(
        "write",
        json!({"path": "old.txt", "content": "after\n"}),
    ))
    .await
    .unwrap();
    let out = tb
        .run(&call(
            "write",
            json!({"path": "sub/new.txt", "content": "hi\n"}),
        ))
        .await
        .unwrap();
    assert_eq!(out.change.unwrap().diff, vec!["@@ line 1", "+hi"]);
    let list = store.list();
    assert_eq!(list.len(), 2);
    assert!(list[0].existed && !list[1].existed);
    assert_eq!(
        std::fs::read(store.dir().join("1-old.txt")).unwrap(),
        b"before\n"
    );
    assert!(store.dir().join("2-sub_new.txt.new").exists());
    // Undo of the new file removes it; of the old one puts it back. The
    // undo's own checkpoint does not shift the agent's numbers.
    store
        .restore(&store.pick(Some(1)).unwrap(), tb.fence())
        .unwrap();
    assert!(!dir.path().join("sub/new.txt").exists());
    store
        .restore(&store.pick(Some(2)).unwrap(), tb.fence())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("old.txt")).unwrap(),
        "before\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_shell_change_is_not_checkpointed() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "x\n");
    let store = keep(&tb, dir.path());
    let out = tb
        .run(&call("bash", json!({"command": "echo y > a.txt"})))
        .await
        .unwrap();
    assert!(out.change.is_none());
    assert!(store.list().is_empty());
}

#[tokio::test]
async fn a_file_bigger_than_the_whole_budget_is_refused_before_it_is_touched() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "0123456789\n");
    let store = Arc::new(Checkpoints::new(dir.path(), "s1").with_cap(4));
    tb.fence().set_checkpoints(store.clone());
    let err = tb
        .run(&call("write", json!({"path": "a.txt", "content": "z\n"})))
        .await
        .expect_err("refused");
    let why = err.to_string();
    assert!(why.contains("max_file_mib"), "{why}");
    assert!(why.contains("copy it"), "{why}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "0123456789\n"
    );
    assert!(store.list().is_empty());
}

#[tokio::test]
async fn a_file_over_the_per_file_cap_is_refused_for_write_and_edit() {
    let (dir, tb) = setup();
    write(dir.path(), "big.txt", "0123456789abcdef\n");
    let store = Arc::new(Checkpoints::new(dir.path(), "s1").with_file_cap(8));
    tb.fence().set_checkpoints(store.clone());
    for c in [
        call("write", json!({"path": "big.txt", "content": "z\n"})),
        call(
            "edit",
            json!({"path": "big.txt", "old": "0123", "new": "x"}),
        ),
    ] {
        let why = tb.run(&c).await.expect_err("refused").to_string();
        assert!(why.contains("[checkpoints] max_file_mib"), "{why}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("big.txt")).unwrap(),
        "0123456789abcdef\n"
    );
    // A small file still goes through.
    write(dir.path(), "small.txt", "ab\n");
    tb.run(&call(
        "write",
        json!({"path": "small.txt", "content": "cd\n"}),
    ))
    .await
    .unwrap();
    assert_eq!(store.list().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_file_is_refused_before_it_is_overwritten() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, tb) = setup();
    write(dir.path(), "secret.txt", "keep me\n");
    let p = dir.path().join("secret.txt");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o200)).unwrap();
    let store = keep(&tb, dir.path());
    let r = tb
        .run(&call(
            "write",
            json!({"path": "secret.txt", "content": "gone\n"}),
        ))
        .await;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    let why = r.expect_err("refused").to_string();
    assert!(why.contains("cannot be read"), "{why}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "keep me\n");
    assert!(store.list().is_empty());
}

#[tokio::test]
async fn a_full_budget_evicts_the_oldest_turns_and_says_so_once() {
    let (dir, tb) = setup();
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(dir.path(), f, &"x".repeat(10_000));
    }
    // Room for about two pre-images and the index.
    let store = Arc::new(Checkpoints::new(dir.path(), "s1").with_cap(25_000));
    tb.fence().set_checkpoints(store.clone());
    let mut notes = Vec::new();
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        store.begin_turn();
        let out = tb
            .run(&call("write", json!({"path": f, "content": "y\n"})))
            .await
            .unwrap();
        notes.push(out.change.unwrap().kept_note);
    }
    let kept: Vec<String> = store.list().iter().map(|c| c.shown.clone()).collect();
    assert_eq!(kept, ["c.txt", "d.txt"]);
    assert_eq!(store.evicted(), 2);
    assert!(notes[2].contains("oldest checkpoints dropped"), "{notes:?}");
    assert!(notes[3].is_empty(), "said once: {notes:?}");
    // Undo reaches the newest changes within the budget.
    store
        .restore(&store.pick(None).unwrap(), tb.fence())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("d.txt")).unwrap(),
        "x".repeat(10_000)
    );
}

#[tokio::test]
async fn the_current_turns_checkpoints_are_never_evicted() {
    let (dir, tb) = setup();
    for f in ["a.txt", "b.txt", "c.txt"] {
        write(dir.path(), f, &"x".repeat(10_000));
    }
    let store = Arc::new(Checkpoints::new(dir.path(), "s1").with_cap(25_000));
    tb.fence().set_checkpoints(store.clone());
    store.begin_turn();
    for f in ["a.txt", "b.txt"] {
        tb.run(&call("write", json!({"path": f, "content": "y\n"})))
            .await
            .unwrap();
    }
    let why = tb
        .run(&call("write", json!({"path": "c.txt", "content": "y\n"})))
        .await
        .expect_err("no room this turn")
        .to_string();
    assert!(why.contains("this turn"), "{why}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("c.txt")).unwrap(),
        "x".repeat(10_000)
    );
    assert_eq!(store.list().len(), 2);
}

#[tokio::test]
async fn a_second_undo_brings_back_what_the_first_replaced() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "one\n");
    let store = keep(&tb, dir.path());
    tb.run(&call(
        "edit",
        json!({"path": "a.txt", "old": "one", "new": "two"}),
    ))
    .await
    .unwrap();
    // Someone edits the file outside the agent; the user answers yes.
    let p = dir.path().join("a.txt");
    std::fs::write(&p, "mine\n").unwrap();
    let first = store.pick(None).unwrap();
    assert!(store.changed_since(&first));
    store.restore(&first, tb.fence()).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "one\n");
    // The bytes the undo replaced were kept: `/undo u1` undoes the undo.
    assert!(
        store.pick(None).is_err(),
        "a plain undo never picks an undo"
    );
    let again = store.pick_undo(1).unwrap();
    assert_eq!(again.undo_of, Some(first.n));
    assert!(!store.changed_since(&again));
    store.restore(&again, tb.fence()).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "mine\n");
}

#[tokio::test]
async fn undoing_a_created_file_can_itself_be_undone() {
    let (dir, tb) = setup();
    let store = keep(&tb, dir.path());
    tb.run(&call("write", json!({"path": "n.txt", "content": "hi\n"})))
        .await
        .unwrap();
    let p = dir.path().join("n.txt");
    store
        .restore(&store.pick(None).unwrap(), tb.fence())
        .unwrap();
    assert!(!p.exists());
    let again = store.pick_undo(1).unwrap();
    assert!(!store.changed_since(&again));
    store.restore(&again, tb.fence()).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "hi\n");
}

#[cfg(unix)]
#[tokio::test]
async fn a_write_through_a_dangling_link_keeps_the_link() {
    let (dir, tb) = setup();
    let store = keep(&tb, dir.path());
    let link = dir.path().join("l.txt");
    std::os::unix::fs::symlink("missing-target.txt", &link).unwrap();
    let r = tb
        .run(&call("write", json!({"path": "l.txt", "content": "hi\n"})))
        .await;
    if r.is_ok() {
        store
            .restore(&store.pick(None).unwrap(), tb.fence())
            .unwrap();
    }
    let m = std::fs::symlink_metadata(&link).expect("still there");
    assert!(m.file_type().is_symlink(), "the link survives");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::PathBuf::from("missing-target.txt")
    );
}

#[tokio::test]
async fn a_binary_write_says_so() {
    let (dir, tb) = setup();
    write(dir.path(), "b.bin", "a\u{0}b");
    let out = tb
        .run(&call("write", json!({"path": "b.bin", "content": "text"})))
        .await
        .unwrap();
    let c = out.change.unwrap();
    assert!(c.diff.is_empty());
    assert_eq!(c.note, "binary file changed");
}

#[tokio::test]
async fn the_checkpoints_folder_is_not_writable_by_the_agent() {
    let (dir, tb) = setup();
    keep(&tb, dir.path());
    let r = tb
        .run(&call(
            "write",
            json!({"path": ".govrun/checkpoints/s1/index.jsonl", "content": "{}"}),
        ))
        .await;
    assert!(r.is_err());
}

#[tokio::test]
async fn an_added_folder_is_read_and_write_but_its_govrun_is_not() {
    let (_ws, tb) = setup();
    let extra = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(extra.path()).unwrap();
    let file = root.join("notes.txt");
    let policy = root.join(".govrun").join("policy.toml");
    std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
    std::fs::write(&policy, "").unwrap();
    let f = tb.fence();
    assert!(matches!(
        f.resolve_write(file.to_str().unwrap()),
        Err(FenceError::Outside(_))
    ));
    f.add_write_root(root.clone());
    assert_eq!(f.resolve_write(file.to_str().unwrap()).unwrap(), file);
    assert!(f.resolve(file.to_str().unwrap()).is_ok());
    assert!(f.set_shell_cwd(&root).is_ok());
    assert!(matches!(
        f.resolve_write(policy.to_str().unwrap()),
        Err(FenceError::HarnessReadOnly(_))
    ));
    tb.run(&call(
        "write",
        json!({"path": file.to_str().unwrap(), "content": "hi"}),
    ))
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hi");
    // Forgotten with the session's grants.
    assert_eq!(f.forget_grants(), 1);
    assert!(f.write_roots().is_empty());
    assert!(f.resolve_write(file.to_str().unwrap()).is_err());
}

#[test]
fn under_an_added_folder_every_nested_git_and_govrun_is_refused() {
    let (_ws, tb) = setup();
    let extra = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(extra.path()).unwrap();
    for d in ["proj/.govrun", "proj/.GIT", "other"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let f = tb.fence();
    f.add_write_root(root.clone());
    let w = |p: &std::path::Path| f.resolve_write(p.to_str().unwrap());
    assert!(matches!(
        w(&root.join("proj/.govrun/policy.toml")),
        Err(FenceError::HarnessReadOnly(_))
    ));
    assert!(matches!(
        w(&root.join("proj/.GoVrun/x")),
        Err(FenceError::HarnessReadOnly(_))
    ));
    assert!(matches!(
        w(&root.join("proj/.GIT/config")),
        Err(FenceError::GitReadOnly(_))
    ));
    assert!(w(&root.join("proj/src.rs")).is_ok());
    #[cfg(unix)]
    {
        // A link route is judged where it lands.
        std::os::unix::fs::symlink(root.join("proj/.govrun"), root.join("other/cfg")).unwrap();
        assert!(matches!(
            w(&root.join("other/cfg/policy.toml")),
            Err(FenceError::HarnessReadOnly(_))
        ));
    }
}

const PEM_BODY: &str = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";

fn pem() -> String {
    format!("-----BEGIN PRIVATE KEY-----\n{PEM_BODY}\n{PEM_BODY}\n-----END PRIVATE KEY-----\n")
}

#[tokio::test]
async fn a_pem_key_body_never_reaches_the_diff() {
    let (_dir, tb) = setup();
    let out = tb
        .run(&call(
            "write",
            json!({"path": "key.pem", "content": format!("before\n{}after\n", pem())}),
        ))
        .await
        .unwrap();
    let c = out.change.unwrap();
    let all = c.diff.join("\n");
    assert!(!all.contains(PEM_BODY), "{all}");
    assert!(all.contains("[redacted"), "{all}");
    assert!(all.contains("+before") && all.contains("after"), "{all}");
}

#[tokio::test]
async fn repeated_undo_walks_back_and_u1_takes_the_first_undo_back() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "one\n");
    let store = keep(&tb, dir.path());
    for (old, new) in [("one", "two"), ("two", "three")] {
        tb.run(&call(
            "edit",
            json!({"path": "a.txt", "old": old, "new": new}),
        ))
        .await
        .unwrap();
    }
    let p = dir.path().join("a.txt");
    store
        .restore(&store.pick(None).unwrap(), tb.fence())
        .unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "two\n");
    store
        .restore(&store.pick(None).unwrap(), tb.fence())
        .unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "one\n");
    assert!(store.pick(None).is_err());
    let u1 = store.pick_undo(1).unwrap();
    store.restore(&u1, tb.fence()).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "three\n");
    // The agent's changes keep their numbers.
    assert_eq!(
        store.pick(Some(3)).unwrap_err(),
        "this session has 2 file changes"
    );
}

#[tokio::test]
async fn a_child_turn_never_evicts_the_parents_running_turn() {
    let (dir, _tb) = setup();
    let root = dir.path().canonicalize().unwrap();
    let store = Arc::new(Checkpoints::new(dir.path(), "s1").with_cap(10_000));
    let pre = vec![b'x'; 4000];
    let parent = store.begin_turn();
    assert!(matches!(
        store.keep(&root.join("p.txt"), "p.txt", Some(&pre), b"y"),
        govrun_tools::checkpoint::Kept::At(1)
    ));
    let child = store.begin_turn();
    store.keep(&root.join("c1.txt"), "c1.txt", Some(&pre), b"y");
    store.keep(&root.join("c2.txt"), "c2.txt", Some(&pre), b"y");
    drop(child);
    drop(parent);
    let kept: Vec<String> = store.list().iter().map(|c| c.shown.clone()).collect();
    assert!(kept.contains(&"p.txt".to_string()), "{kept:?}");
    assert_eq!(store.evicted(), 0);
}

#[tokio::test]
async fn a_checkpoint_that_cannot_be_saved_refuses_the_change() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "keep\n");
    std::fs::create_dir_all(dir.path().join(".govrun")).unwrap();
    std::fs::write(
        dir.path().join(".govrun").join("checkpoints"),
        "not a folder",
    )
    .unwrap();
    keep(&tb, dir.path());
    let why = tb
        .run(&call(
            "write",
            json!({"path": "a.txt", "content": "gone\n"}),
        ))
        .await
        .expect_err("refused")
        .to_string();
    assert!(why.contains("checkpoint could not be saved"), "{why}");
    assert!(why.contains("nothing was changed"), "{why}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "keep\n"
    );
}
