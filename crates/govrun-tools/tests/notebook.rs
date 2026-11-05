//! `.ipynb` files by cell in read, edit and grep.

mod common;

use std::sync::Arc;

use common::{call, setup, write};
use govrun_tools::checkpoint::Checkpoints;
use serde_json::{Value, json};

fn nb() -> String {
    let b64 = "A".repeat(32 * 1024);
    let v = json!({
        "cells": [
            {"cell_type": "markdown", "metadata": {}, "source": ["# Title\n", "intro text"]},
            {"cell_type": "code", "execution_count": 3, "metadata": {"tags": ["x"]},
             "outputs": [
                {"output_type": "stream", "name": "stdout", "text": ["a\n", "b\n", "c\n"]},
                {"output_type": "display_data", "metadata": {},
                 "data": {"image/png": b64, "text/plain": ["<Figure>"]}},
                {"output_type": "error", "ename": "NameError", "evalue": "name 'q' is not defined",
                 "traceback": ["\u{1b}[31mt1\u{1b}[0m", "t2", "t3", "t4", "t5", "t6", "t7"]}
             ],
             "source": ["import os\n", "total = 1\n", "print(total)"]},
            {"cell_type": "code", "execution_count": 4, "metadata": {}, "outputs": [],
             "source": ["total = 2\n", "print(total)"]}
        ],
        "metadata": {"kernelspec": {"language": "python", "name": "python3"}},
        "nbformat": 4,
        "nbformat_minor": 4
    });
    let mut s = serde_json::to_string_pretty(&v).unwrap().replace("  ", " ");
    s.push('\n');
    s
}

#[tokio::test]
async fn read_shows_cells_and_summarises_outputs_never_base64() {
    let (dir, tb) = setup();
    write(dir.path(), "a.ipynb", &nb());
    let out = tb
        .run(&call("read", json!({"path": "a.ipynb"})))
        .await
        .unwrap();
    let t = &out.text;
    assert!(t.contains("cell 1 (markdown)"), "{t}");
    assert!(t.contains("cell 2 (code, python)"), "{t}");
    assert!(t.contains("2│total = 1"), "{t}");
    assert!(t.contains("output: 3 lines text"), "{t}");
    assert!(t.contains("output: image/png 24 KB"), "{t}");
    assert!(
        t.contains("output: error NameError: name 'q' is not defined"),
        "{t}"
    );
    assert!(
        t.contains("t5") && !t.contains("t6"),
        "five trace lines: {t}"
    );
    assert!(!t.contains("AAAA") && !t.contains('\u{1b}'), "{t}");
    // A range selects cells.
    let one = tb
        .run(&call(
            "read",
            json!({"path": "a.ipynb", "start": 3, "end": 3}),
        ))
        .await
        .unwrap();
    assert!(
        one.text.contains("cell 3") && !one.text.contains("cell 2"),
        "{}",
        one.text
    );
}

#[tokio::test]
async fn edit_changes_one_cells_source_and_keeps_the_rest_of_the_json() {
    let (dir, tb) = setup();
    let before = nb();
    write(dir.path(), "a.ipynb", &before);
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "a.ipynb", "old": "total = 1", "new": "total = 10"}),
        ))
        .await
        .unwrap();
    assert!(
        out.text.contains("-total = 1\n") && out.text.contains("+total = 10\n"),
        "{}",
        out.text
    );
    let after = std::fs::read_to_string(dir.path().join("a.ipynb")).unwrap();
    let (b, a): (Value, Value) = (
        serde_json::from_str(&before).unwrap(),
        serde_json::from_str(&after).unwrap(),
    );
    assert_eq!(
        a["cells"][1]["source"],
        json!(["import os\n", "total = 10\n", "print(total)"])
    );
    assert_eq!(a["cells"][1]["execution_count"], Value::Null);
    assert_eq!(a["cells"][1]["outputs"], b["cells"][1]["outputs"]);
    assert_eq!(a["cells"][1]["metadata"], b["cells"][1]["metadata"]);
    assert_eq!(a["cells"][2], b["cells"][2]);
    assert_eq!(a["metadata"], b["metadata"]);
    assert!(
        after.ends_with("}\n") && after.contains("\n \"cells\""),
        "layout kept"
    );
    // The edit alone changed the file: the same edit back gives the bytes back.
    tb.run(&call(
        "edit",
        json!({"path": "a.ipynb", "old": "total = 10", "new": "total = 1", "cell": 2}),
    ))
    .await
    .unwrap();
    let again: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("a.ipynb")).unwrap())
            .unwrap();
    assert_eq!(again["cells"][1]["source"], b["cells"][1]["source"]);
}

#[tokio::test]
async fn an_ambiguous_match_across_cells_names_them() {
    let (dir, tb) = setup();
    write(dir.path(), "a.ipynb", &nb());
    let err = tb
        .run(&call(
            "edit",
            json!({"path": "a.ipynb", "old": "print(total)", "new": "print(1)"}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("cells 2, 3"), "{err}");
    let ok = tb
        .run(&call(
            "edit",
            json!({"path": "a.ipynb", "old": "print(total)", "new": "print(1)", "cell": 3}),
        ))
        .await;
    assert!(ok.is_ok());
}

#[tokio::test]
async fn new_cell_and_delete_cell_work_and_undo_restores_the_file() {
    let (dir, tb) = setup();
    let before = nb();
    write(dir.path(), "a.ipynb", &before);
    let store = Arc::new(Checkpoints::new(dir.path(), "s1"));
    tb.fence().set_checkpoints(store.clone());
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "a.ipynb",
                   "new_cell": {"after": 1, "kind": "markdown", "source": "## Next\nmore"}}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.change.as_ref().unwrap().diff,
        vec!["@@ cell 2 added (markdown)", "+## Next", "+more"]
    );
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("a.ipynb")).unwrap())
            .unwrap();
    assert_eq!(v["cells"].as_array().unwrap().len(), 4);
    assert_eq!(v["cells"][1]["source"], json!(["## Next\n", "more"]));
    tb.run(&call("edit", json!({"path": "a.ipynb", "delete_cell": 2})))
        .await
        .unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("a.ipynb")).unwrap())
            .unwrap();
    assert_eq!(v["cells"].as_array().unwrap().len(), 3);
    store
        .restore(&store.pick(Some(1)).unwrap(), tb.fence())
        .unwrap();
    store
        .restore(&store.pick(Some(2)).unwrap(), tb.fence())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.ipynb")).unwrap(),
        before
    );
}

#[tokio::test]
async fn grep_searches_cell_sources_only() {
    let (dir, tb) = setup();
    write(dir.path(), "a.ipynb", &nb());
    let out = tb
        .run(&call("grep", json!({"pattern": "total = 2"})))
        .await
        .unwrap();
    assert!(out.text.contains("a.ipynb:cell 3"), "{}", out.text);
    // Text that is only in an output is not found.
    let none = tb
        .run(&call("grep", json!({"pattern": "NameError|Figure|AAAA"})))
        .await
        .unwrap();
    assert!(!none.text.contains("a.ipynb"), "{}", none.text);
}

#[tokio::test]
async fn a_bad_notebook_falls_back_on_read_and_refuses_edit() {
    let (dir, tb) = setup();
    write(dir.path(), "bad.ipynb", "{ not json\nsecond line\n");
    let out = tb
        .run(&call("read", json!({"path": "bad.ipynb"})))
        .await
        .unwrap();
    assert!(
        out.text.starts_with("note: not read as a notebook"),
        "{}",
        out.text
    );
    assert!(out.text.contains("│second line"), "{}", out.text);
    let err = tb
        .run(&call(
            "edit",
            json!({"path": "bad.ipynb", "old": "second", "new": "2nd"}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("not edited as a notebook"), "{err}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("bad.ipynb")).unwrap(),
        "{ not json\nsecond line\n"
    );
    // A patch refuses a notebook edit with its reason.
    write(dir.path(), "a.ipynb", &nb());
    let err = tb
        .run(&call(
            "patch",
            json!({"edits": [{"path": "a.ipynb", "old": "total = 1", "new": "x"}]}),
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("notebook"), "{err}");
}
