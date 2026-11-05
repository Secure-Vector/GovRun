mod common;

use common::{call, setup, toolbox_with, write};
use govrun_tools::Limits;
use serde_json::json;

#[tokio::test]
async fn glob_respects_gitignore_and_skips() {
    let (dir, tb) = setup();
    write(dir.path(), ".gitignore", "ignored/\n*.log\n");
    write(dir.path(), "src/a.rs", "a");
    write(dir.path(), "src/b/c.rs", "c");
    write(dir.path(), "ignored/d.rs", "d");
    write(dir.path(), "target/e.rs", "e");
    write(dir.path(), "node_modules/f.rs", "f");
    write(dir.path(), ".govrun/spill/g.rs", "g");
    write(dir.path(), "x.log", "x");
    let out = tb
        .run(&call("glob", json!({"pattern": "**/*.rs"})))
        .await
        .unwrap();
    assert!(
        out.text == "paths[2]: src/a.rs,src/b/c.rs\n"
            || out.text == "paths[2]: src/b/c.rs,src/a.rs\n",
        "{}",
        out.text
    );
    let out = tb
        .run(&call("glob", json!({"pattern": "*.rs", "path": "src/b"})))
        .await
        .unwrap();
    assert_eq!(out.text, "paths[1]: src/b/c.rs\n");
}

#[tokio::test]
async fn glob_is_newest_first_and_capped() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        glob_max_entries: 3,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    for i in 0..5 {
        write(dir.path(), &format!("f{i}.txt"), "x");
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + i);
        let f = std::fs::File::options()
            .write(true)
            .open(dir.path().join(format!("f{i}.txt")))
            .unwrap();
        f.set_modified(t).unwrap();
    }
    let out = tb
        .run(&call("glob", json!({"pattern": "*.txt"})))
        .await
        .unwrap();
    assert_eq!(out.text, "more: 2\npaths[3]: f4.txt,f3.txt,f2.txt\n");
}

#[tokio::test]
async fn grep_groups_by_file_with_context() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "zero\none\nneedle here\nthree\nfour\n");
    write(dir.path(), "b.txt", "Needle again\n");
    std::fs::write(dir.path().join("c.bin"), b"needle\0binary").unwrap();
    let out = tb
        .run(&call("grep", json!({"pattern": "needle", "context": 1})))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "matches[3]{file,hit,line,text}:\n  a.txt,false,2,one\n  a.txt,true,3,needle here\n  a.txt,false,4,three\n"
    );
    let out = tb
        .run(&call(
            "grep",
            json!({"pattern": "needle", "case_insensitive": true}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "matches[2]{file,line,text}:\n  a.txt,3,needle here\n  b.txt,1,Needle again\n"
    );
    assert_eq!(out.summary, "grep 'needle' → 2 matches in 2 files");
    let out = tb
        .run(&call(
            "grep",
            json!({"pattern": "needle", "glob": "b.*", "case_insensitive": true}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "matches[1]{file,line,text}:\n  b.txt,1,Needle again\n"
    );
}

#[tokio::test]
async fn grep_respects_gitignore_and_cap() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        grep_max_matches: 5,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    write(dir.path(), ".gitignore", "skip.txt\n");
    write(dir.path(), "skip.txt", "hit\n");
    let many: String = (0..20).map(|_| "hit\n").collect();
    write(dir.path(), "many.txt", &many);
    let out = tb
        .run(&call("grep", json!({"pattern": "hit"})))
        .await
        .unwrap();
    assert!(!out.text.contains("skip.txt"));
    assert_eq!(
        out.text
            .lines()
            .filter(|l| l.starts_with("  many.txt,"))
            .count(),
        5
    );
    assert!(
        out.text
            .starts_with("capped: 5\nmatches[5]{file,line,text}:\n")
    );
    let out = tb.run(&call("grep", json!({"pattern": "("}))).await;
    assert!(out.is_err());
}

#[tokio::test]
async fn grep_stops_at_time_cap() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        grep_timeout: std::time::Duration::ZERO,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    write(dir.path(), "a.txt", "hit\n");
    let out = tb
        .run(&call("grep", json!({"pattern": "hit"})))
        .await
        .unwrap();
    assert!(out.text.contains("stopped: time cap 0 s"), "{}", out.text);
}

#[tokio::test]
async fn harness_state_is_never_searched_but_still_readable() {
    let (dir, tb) = setup();
    write(dir.path(), "src/a.rs", "marker in source\n");
    write(
        dir.path(),
        ".govrun/sessions/s.jsonl",
        "marker in session\n",
    );
    write(dir.path(), ".govrun/memory/digest.md", "marker in memory\n");
    write(dir.path(), ".govrun/brief.md", "marker in brief\n");
    write(
        dir.path(),
        ".govrun/spill/0123456789abcdef.txt",
        "marker in spill\n",
    );
    let out = tb
        .run(&call("grep", json!({"pattern": "marker"})))
        .await
        .unwrap();
    assert!(out.text.contains("src/a.rs"), "{}", out.text);
    assert!(!out.text.contains(".govrun"), "{}", out.text);
    let out = tb
        .run(&call("glob", json!({"pattern": "**/*"})))
        .await
        .unwrap();
    assert!(!out.text.contains(".govrun"), "{}", out.text);
    for path in [
        ".govrun/spill/0123456789abcdef.txt",
        ".govrun/brief.md",
        ".govrun/memory/digest.md",
    ] {
        let out = tb
            .run(&call("read", json!({ "path": path })))
            .await
            .unwrap();
        assert!(out.text.contains("marker in"), "{path}: {}", out.text);
    }
}
