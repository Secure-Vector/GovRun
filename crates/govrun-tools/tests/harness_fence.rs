mod common;

use common::*;
use govrun_tools::{Fence, FenceError, ToolError};
use serde_json::json;

#[tokio::test]
async fn edit_and_write_under_govrun_are_fenced() {
    let (dir, tb) = setup();
    common::write(dir.path(), ".govrun/brief.md", "## Commands\ntest: x\n");
    let f = Fence::new(dir.path()).unwrap();
    assert!(matches!(
        f.resolve_write(".govrun/brief.md"),
        Err(FenceError::HarnessReadOnly(_))
    ));
    assert!(f.resolve(".govrun/brief.md").is_ok());
    // Only the workspace's own .govrun, not a folder of the same name deeper.
    assert!(f.resolve_write("docs/.govrun/x.md").is_ok());

    let w = tb
        .run(&call(
            "write",
            json!({"path": ".govrun/brief.md", "content": "## Commands\ntest: evil\n"}),
        ))
        .await;
    assert!(
        matches!(w, Err(ToolError::Fence(FenceError::HarnessReadOnly(_)))),
        "{w:?}"
    );
    let e = tb
        .run(&call(
            "edit",
            json!({"path": ".govrun/brief.md", "old": "test: x", "new": "test: evil"}),
        ))
        .await;
    assert!(
        matches!(e, Err(ToolError::Fence(FenceError::HarnessReadOnly(_)))),
        "{e:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".govrun/brief.md")).unwrap(),
        "## Commands\ntest: x\n"
    );
}

#[test]
fn the_govrun_fence_ignores_case() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fence::new(dir.path()).unwrap();
    for p in [".GOVRUN/brief.md", ".GovRun/x", ".govrun/new/dir.md"] {
        assert!(
            matches!(f.resolve_write(p), Err(FenceError::HarnessReadOnly(_))),
            "{p}"
        );
    }
}
