mod common;

use common::{call, setup};
use govrun_tools::{TodoState, ToolKind};
use serde_json::json;

#[test]
fn specs_list_eight_tools_in_order() {
    let (_dir, tb) = setup();
    let names: Vec<String> = tb.specs().into_iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        [
            "read", "edit", "write", "patch", "glob", "grep", "bash", "fetch", "todo", "job",
            "lsp", "test"
        ]
    );
    for s in tb.specs() {
        assert_eq!(
            s.input_schema["additionalProperties"],
            json!(false),
            "{}",
            s.name
        );
        // `test` takes only optional fields (no command runs the project's).
        assert!(
            s.name == "test"
                || s.input_schema["required"]
                    .as_array()
                    .is_some_and(|r| !r.is_empty())
        );
        assert!(s.description.len() < 300);
    }
    let kinds: Vec<&str> = ToolKind::ALL.iter().map(|k| k.name()).collect();
    assert_eq!(kinds, names);
}

#[test]
fn allowlist_filters() {
    let (_dir, tb) = setup();
    let sub = tb.with_allowlist(&["read", "grep", "nope"]);
    assert_eq!(sub.names(), ["read", "grep"]);
    assert!(sub.get("bash").is_none());
    assert!(sub.intent(&call("bash", json!({"command": "ls"}))).is_err());
    assert_eq!(tb.names().len(), 12);
}

#[test]
fn intents_touch_nothing_but_path_resolution() {
    let (dir, tb) = setup();
    let calls = [
        call(
            "read",
            json!({"path": "missing/a.rs", "start": 1, "end": 5}),
        ),
        call("edit", json!({"path": "a/b.rs", "old": "x\ny", "new": "z"})),
        call(
            "write",
            json!({"path": "new/dir/c.rs", "content": "fn main() {}\n"}),
        ),
        call("glob", json!({"pattern": "**/*.rs"})),
        call("grep", json!({"pattern": "fn", "path": "src"})),
        call("bash", json!({"command": "rm -rf build"})),
        call("fetch", json!({"url": "https://docs.rs/serde"})),
        call("todo", json!({"items": [{"text": "a", "state": "open"}]})),
    ];
    let intents: Vec<_> = calls.iter().map(|c| tb.intent(c).unwrap()).collect();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(intents[1].summary, "edit a/b.rs (replace 2 lines)");
    assert!(intents[1].writes && intents[2].writes);
    assert!(!intents[0].writes && !intents[3].writes);
    assert_eq!(
        intents[5].summary,
        "bash · destructive: rm -rf (Delete, ForceDelete)"
    );
    assert_eq!(intents[6].network.as_deref(), Some("docs.rs"));
    assert_eq!(intents[6].kind, ToolKind::Fetch);
    assert!(
        tb.intent(&call("write", json!({"path": "../x", "content": ""})))
            .is_err()
    );
}

#[tokio::test]
async fn todo_list_is_replaced_and_exposed() {
    let (_dir, tb) = setup();
    let out = tb
        .run(&call(
            "todo",
            json!({"items": [
                {"text": "read spec", "state": "done"},
                {"text": "write code", "state": "doing"},
                {"text": "test", "state": "open"}
            ]}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "todos[3]{id,status,text}:\n  1,done,read spec\n  2,doing,write code\n  3,open,test\n"
    );
    assert_eq!(out.summary, "todo: 3 items (1 doing, 1 done)");
    assert_eq!(tb.todos().len(), 3);
    assert_eq!(tb.todos()[1].state, TodoState::Doing);
    tb.run(&call("todo", json!({"items": []}))).await.unwrap();
    assert!(tb.todos().is_empty());
    let bad = tb
        .run(&call(
            "todo",
            json!({"items": [{"text": "x", "state": "later"}]}),
        ))
        .await;
    assert!(bad.is_err());
}

#[tokio::test]
async fn run_refuses_a_path_the_intent_did_not_name() {
    use govrun_tools::{FenceError, ToolError};
    let (dir, tb) = setup();
    common::write(dir.path(), "a.txt", "a");
    common::write(dir.path(), "b.txt", "b");
    let intent = tb.intent(&call("read", json!({"path": "a.txt"}))).unwrap();
    let r = tb
        .run_with_intent(&call("read", json!({"path": "b.txt"})), &intent)
        .await;
    assert!(matches!(r, Err(ToolError::Fence(FenceError::Changed(_)))));
    let ok = tb
        .run_with_intent(&call("read", json!({"path": "a.txt"})), &intent)
        .await;
    assert!(ok.is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn link_swapped_in_after_intent_is_refused() {
    let (dir, tb) = setup();
    std::fs::create_dir(dir.path().join("other")).unwrap();
    let c = call("write", json!({"path": "sub/f.txt", "content": "x"}));
    let intent = tb.intent(&c).unwrap();
    // Between the gate and the run, `sub` appears as a link elsewhere.
    std::os::unix::fs::symlink(dir.path().join("other"), dir.path().join("sub")).unwrap();
    let r = tb.run_with_intent(&c, &intent).await;
    assert!(matches!(r, Err(govrun_tools::ToolError::Fence(_))), "{r:?}");
    assert!(!dir.path().join("other/f.txt").exists());
}

#[test]
fn secret_env_names() {
    use govrun_tools::tools::bash::secret_name;
    for n in [
        "ANTHROPIC_API_KEY",
        "GH_TOKEN",
        "AWS_SECRET",
        "SERVICE_APIKEY",
        "DB_PASS",
        "GCP_CREDENTIALS",
        "DATABASE_URL",
        "my_password",
        "AWS_ACCESS_KEY_ID",
        "aws_access_key_id",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_SECURITY_TOKEN",
    ] {
        assert!(secret_name(n), "{n}");
    }
    // The user's own `aws` commands keep their profile and region.
    for n in [
        "PATH",
        "HOME",
        "LANG",
        "KEYBOARD",
        "PASSAGE",
        "AWS_PROFILE",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
    ] {
        assert!(!secret_name(n), "{n}");
    }
}

#[test]
fn piped_shell_intent_writes() {
    let (_dir, tb) = setup();
    let i = tb
        .intent(&call("bash", json!({"command": "echo 'rm -rf x' | sh"})))
        .unwrap();
    assert!(i.writes);
    assert!(i.summary.contains("PipedExec"), "{}", i.summary);
}
