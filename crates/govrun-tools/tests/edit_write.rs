mod common;

use common::{call, setup, write};
use govrun_tools::ToolError;
use serde_json::json;

#[tokio::test]
async fn single_match_is_replaced() {
    let (dir, tb) = setup();
    write(dir.path(), "a.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("a.rs");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o750)).unwrap();
    }
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "a.rs", "old": "fn b() {}", "new": "fn b() -> u8 { 1 }"}),
        ))
        .await
        .unwrap();
    let now = std::fs::read_to_string(dir.path().join("a.rs")).unwrap();
    assert_eq!(now, "fn a() {}\nfn b() -> u8 { 1 }\nfn c() {}\n");
    assert!(out.text.contains("-fn b() {}\n+fn b() -> u8 { 1 }\n"));
    assert!(out.text.contains(" fn a() {}\n"));
    assert_eq!(out.files_touched.len(), 1);
    // No temporary files left behind.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("a.rs"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o750);
    }
}

#[tokio::test]
async fn no_match_offers_three_closest_lines() {
    let (dir, tb) = setup();
    write(
        dir.path(),
        "a.rs",
        "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;\nprintln!(\"done\");\nlet alpah = 4;\n",
    );
    let r = tb
        .run(&call(
            "edit",
            json!({"path": "a.rs", "old": "let alpha = 9;", "new": "x"}),
        ))
        .await;
    let Err(ToolError::NoMatch { closest }) = r else {
        panic!("expected NoMatch");
    };
    assert_eq!(closest.len(), 3);
    assert_eq!(closest[0].line, 1);
    assert!(closest.iter().any(|c| c.line == 5));
    assert!(closest.iter().all(|c| c.line != 4));
}

#[tokio::test]
async fn two_matches_are_ambiguous_unless_all() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "x = 1\ny = 2\nx = 1\n");
    let r = tb
        .run(&call(
            "edit",
            json!({"path": "a.txt", "old": "x = 1", "new": "x = 3"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::Ambiguous { matches: 2 })));
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "a.txt", "old": "x = 1", "new": "x = 3", "all": true}),
        ))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "x = 3\ny = 2\nx = 3\n"
    );
    assert!(out.summary.contains("2 replacements"));
}

#[tokio::test]
async fn crlf_is_preserved() {
    let (dir, tb) = setup();
    write(dir.path(), "w.txt", "one\r\ntwo\r\nthree\r\n");
    tb.run(&call(
        "edit",
        json!({"path": "w.txt", "old": "two\nthree", "new": "2\n3"}),
    ))
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("w.txt")).unwrap(),
        "one\r\n2\r\n3\r\n"
    );
}

#[tokio::test]
async fn edit_never_creates_and_git_is_refused() {
    let (dir, tb) = setup();
    let r = tb
        .run(&call(
            "edit",
            json!({"path": "new.txt", "old": "a", "new": "b"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::NotFound(_))));
    assert!(!dir.path().join("new.txt").exists());
    write(dir.path(), ".git/config", "a");
    let r = tb
        .run(&call(
            "edit",
            json!({"path": ".git/config", "old": "a", "new": "b"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::Fence(_))));
}

#[tokio::test]
async fn concurrent_edits_of_two_files() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "alpha\n");
    write(dir.path(), "b.txt", "beta\n");
    let ca = call("edit", json!({"path": "a.txt", "old": "alpha", "new": "A"}));
    let cb = call("edit", json!({"path": "b.txt", "old": "beta", "new": "B"}));
    let (ra, rb) = tokio::join!(tb.run(&ca), tb.run(&cb));
    ra.unwrap();
    rb.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "A\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
        "B\n"
    );
}

#[tokio::test]
async fn write_creates_parents_then_overwrites() {
    let (dir, tb) = setup();
    let out = tb
        .run(&call(
            "write",
            json!({"path": "deep/er/f.txt", "content": "a\nb\n"}),
        ))
        .await
        .unwrap();
    assert_eq!(out.text, "wrote deep/er/f.txt (2 lines, 4 bytes), created");
    let out = tb
        .run(&call(
            "write",
            json!({"path": "deep/er/f.txt", "content": "c"}),
        ))
        .await
        .unwrap();
    assert!(out.text.ends_with("overwrote"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("deep/er/f.txt")).unwrap(),
        "c"
    );
}

#[tokio::test]
async fn write_refuses_git_and_escapes() {
    let (dir, tb) = setup();
    let r = tb
        .run(&call(
            "write",
            json!({"path": ".git/hooks/pre-commit", "content": "x"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::Fence(_))));
    assert!(!dir.path().join(".git").exists());
    let r = tb
        .run(&call(
            "write",
            json!({"path": "../escape.txt", "content": "x"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::Fence(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn planted_temp_symlinks_are_not_followed() {
    let outer = tempfile::tempdir().unwrap();
    let ws = outer.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let outside = outer.path().join("outside.txt");
    std::fs::write(&outside, "keep").unwrap();
    // Plant links at every temp name the old naming scheme would have used.
    let pid = std::process::id();
    for n in 0..64 {
        std::os::unix::fs::symlink(&outside, ws.join(format!(".f.txt.{pid}.{n}.tmp"))).unwrap();
    }
    let (tb, _) = common::toolbox_with(&ws, govrun_tools::Limits::default());
    tb.run(&call("write", json!({"path": "f.txt", "content": "new"})))
        .await
        .unwrap();
    tb.run(&call(
        "edit",
        json!({"path": "f.txt", "old": "new", "new": "newer"}),
    ))
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(ws.join("f.txt")).unwrap(), "newer");
}

#[cfg(unix)]
#[tokio::test]
async fn edit_keeps_restrictive_mode() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, tb) = setup();
    write(dir.path(), "s.env", "A=1\n");
    let p = dir.path().join("s.env");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    tb.run(&call(
        "edit",
        json!({"path": "s.env", "old": "A=1", "new": "A=2"}),
    ))
    .await
    .unwrap();
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
