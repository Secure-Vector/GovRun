//! Quality guard for TOON results: every structured result decodes back to
//! the data the tool produced, with no field dropped, and table lines stay
//! readable.

mod common;

use common::{call, setup, write};
use govrun_tools::toon::{self, decode, decode_inline};
use serde_json::{Value, json};

fn no_wide_structure(text: &str) {
    for l in text.lines() {
        let field = l.trim_start().trim_start_matches("- ");
        if !field.starts_with("text: ") {
            assert!(l.chars().count() <= 200, "row over 200 chars: {l}");
        }
    }
}

#[tokio::test]
async fn grep_decodes_to_every_match() {
    let (dir, tb) = setup();
    let lines = [
        "let a = f(x, y); // needle",
        "  needle: \"quoted\" [1] {2}",
        "plain needle",
    ];
    write(dir.path(), "src/a.rs", &lines.join("\n"));
    let long = format!("needle {}", "z".repeat(250));
    write(dir.path(), "src/b.rs", &format!("{long}\nneedle short\n"));
    let out = tb
        .run(&call("grep", json!({"pattern": "needle", "path": "src"})))
        .await
        .unwrap();
    no_wide_structure(&out.text);
    let v = decode(&out.text).unwrap();
    let mut rows: Vec<Value> = v["matches"].as_array().unwrap().clone();
    rows.extend(v["wide"].as_array().unwrap().iter().cloned());
    rows.sort_by_key(|r| (r["file"].to_string(), r["line"].as_u64()));
    let mut want = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        want.push(json!({"file": "src/a.rs", "line": i + 1, "text": l}));
    }
    want.push(json!({"file": "src/b.rs", "line": 1, "text": long}));
    want.push(json!({"file": "src/b.rs", "line": 2, "text": "needle short"}));
    assert_eq!(rows, want);
    assert_eq!(v["wide"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn grep_keeps_redaction() {
    let (dir, tb) = setup();
    write(dir.path(), "k.txt", "aws AKIAABCDEFGHIJKLMNOP here\n");
    let out = tb
        .run(&call("grep", json!({"pattern": "aws"})))
        .await
        .unwrap();
    assert!(!out.text.contains("AKIAABCDEFGHIJKLMNOP"));
    let v = decode(&out.text).unwrap();
    assert_eq!(v["matches"][0]["text"], json!("aws [redacted:aws] here"));
}

#[tokio::test]
async fn glob_groups_by_folder_and_flattens_back() {
    let (dir, tb) = setup();
    let mut want = Vec::new();
    for d in ["crates/alpha/src/tools", "crates/beta/src/render"] {
        for f in 0..40 {
            let p = format!("{d}/module_number_{f}.rs");
            write(dir.path(), &p, "x");
            want.push(p);
        }
    }
    write(dir.path(), "top.rs", "x");
    want.push("top.rs".into());
    let out = tb
        .run(&call("glob", json!({"pattern": "**/*.rs"})))
        .await
        .unwrap();
    assert!(out.text.starts_with("dirs["), "{}", out.text);
    no_wide_structure(&out.text);
    let v = decode(&out.text).unwrap();
    let mut got: Vec<String> = v["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|d| {
            let dir = d["dir"].as_str().unwrap().to_string();
            d["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |f| match dir.as_str() {
                    "." => f.as_str().unwrap().to_string(),
                    dir => format!("{dir}/{}", f.as_str().unwrap()),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    // Grouping is chosen only because it is shorter than the flat list.
    let flat = toon::to_toon(&json!({ "paths": want }));
    assert!(toon::token_estimate(&out.text) < toon::token_estimate(&flat));
}

#[tokio::test]
async fn todo_decodes_to_the_list() {
    let (_dir, tb) = setup();
    let items = json!([
        {"text": "read, then plan: step 1", "state": "done"},
        {"text": "true", "state": "doing"},
        {"text": "", "state": "open"}
    ]);
    let out = tb
        .run(&call("todo", json!({ "items": items })))
        .await
        .unwrap();
    let v = decode(&out.text).unwrap();
    let back: Vec<Value> = v["todos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| json!({"text": t["text"], "state": t["status"]}))
        .collect();
    assert_eq!(Value::Array(back), items);
    assert_eq!(v["todos"][2]["id"], json!(3));
    let out = tb.run(&call("todo", json!({"items": []}))).await.unwrap();
    assert_eq!(out.text, "todos[0]:\n");
}

#[test]
fn outline_toon_keeps_every_symbol() {
    let src = "pub struct A;\nimpl<T: Clone, U> From<T> for A {\n    fn from(_: T) -> Self { A }\n}\nfn b() {}\n";
    let syms = govrun_tools::outline::symbols("rs", src);
    let v = decode(&govrun_tools::outline::toon("rs", src)).unwrap();
    let rows = v["symbols"].as_array().unwrap();
    assert_eq!(rows.len(), syms.len());
    for (r, s) in rows.iter().zip(&syms) {
        assert_eq!(r["kind"], json!(s.kind));
        assert_eq!(r["name"], json!(s.name));
        assert_eq!(r["lines"], json!(format!("{}-{}", s.start, s.end)));
    }
}

#[tokio::test]
async fn read_header_and_bash_trailer_decode() {
    let (dir, tb) = setup();
    write(dir.path(), "a, b.txt", "x\ny\n");
    let out = tb
        .run(&call("read", json!({"path": "a, b.txt", "start": 2})))
        .await
        .unwrap();
    let head = decode_inline(out.text.lines().next().unwrap()).unwrap();
    assert_eq!(
        head,
        vec![
            ("file".to_string(), json!("a, b.txt")),
            ("lines".to_string(), json!("2-2")),
            ("total".to_string(), json!(2)),
        ]
    );
    let out = tb
        .run(&call("bash", json!({"command": "printf abc"})))
        .await
        .unwrap();
    let tail = decode_inline(out.text.lines().last().unwrap()).unwrap();
    let keys: Vec<&str> = tail.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["exit", "duration", "bytes"]);
    assert_eq!(tail[0].1, json!(0));
    assert_eq!(tail[2].1, json!(3));
    assert!(out.text.starts_with("abc\n"));
}

#[tokio::test]
async fn edit_returns_only_changed_hunks() {
    let (dir, tb) = setup();
    let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    let body = body
        .replace("line 5\n", "old 5\n")
        .replace("line 25\n", "old 25\n");
    write(dir.path(), "f.txt", &body);
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "f.txt", "old": "old", "new": "new", "all": true}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "edit: f.txt, replacements: 2\n\
         @@ -3,5 +3,5 @@\n line 3\n line 4\n-old 5\n+new 5\n line 6\n line 7\n\
         @@ -23,5 +23,5 @@\n line 23\n line 24\n-old 25\n+new 25\n line 26\n line 27\n"
    );
    assert!(!out.text.contains("line 15"));
    // Adding lines shifts the numbering of later hunks.
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "f.txt", "old": "line 1\n", "new": "line 1\nextra\n"}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "edit: f.txt, replacements: 1\n@@ -1,3 +1,4 @@\n-line 1\n+line 1\n+extra\n line 2\n line 3\n"
    );
}

#[test]
fn legend_is_shared_and_short() {
    assert_eq!(govrun_tools::spec::LEGEND, toon::LEGEND);
    assert!(toon::token_estimate(govrun_tools::spec::LEGEND) < 120);
    let limits = govrun_tools::Limits::default();
    for s in [
        govrun_tools::spec::grep(&limits),
        govrun_tools::spec::glob(&limits),
        govrun_tools::spec::todo(&limits),
    ] {
        assert!(
            !s.description.contains("compact form of JSON"),
            "{}",
            s.name
        );
    }
}

#[test]
fn estimate_matches_the_ledger() {
    use govrun_context::TokenCounter;
    for s in ["", "abc", "a longer piece of text, with é and 漢 and 🙂"] {
        assert_eq!(
            toon::token_estimate(s),
            govrun_context::Heuristic.count(s),
            "{s}"
        );
    }
}

#[tokio::test]
async fn edit_diff_edge_cases() {
    let (dir, tb) = setup();
    let cases = [
        // Two matches on one line: one hunk line.
        (
            "a a\nb\n",
            "a",
            "x",
            true,
            "@@ -1,2 +1,2 @@\n-a a\n+x x\n b\n",
        ),
        // A whole line removed.
        (
            "k\ndel\nm\n",
            "del\n",
            "",
            false,
            "@@ -1,3 +1,2 @@\n k\n-del\n m\n",
        ),
        // Joining two lines.
        (
            "p\nq\nr\n",
            "p\n",
            "P",
            false,
            "@@ -1,3 +1,2 @@\n-p\n-q\n+Pq\n r\n",
        ),
        // Last line without a newline.
        ("u\nv", "v", "w", false, "@@ -1,2 +1,2 @@\n u\n-v\n+w\n"),
    ];
    for (i, (body, old, new, all, want)) in cases.into_iter().enumerate() {
        let name = format!("e{i}.txt");
        write(dir.path(), &name, body);
        let out = tb
            .run(&call(
                "edit",
                json!({"path": name, "old": old, "new": new, "all": all}),
            ))
            .await
            .unwrap();
        let (_, diff) = out.text.split_once('\n').unwrap();
        assert_eq!(diff, want, "case {i}");
    }
}

#[tokio::test]
async fn edit_diff_is_capped() {
    let (dir, tb) = setup();
    let body: String = (1..=400).map(|i| format!("row {i}\n")).collect();
    write(dir.path(), "big.txt", &body);
    let new = body.replace("row", "ROW");
    let out = tb
        .run(&call(
            "edit",
            json!({"path": "big.txt", "old": body, "new": new}),
        ))
        .await
        .unwrap();
    let lines: Vec<&str> = out.text.lines().collect();
    // Header, 80 diff lines, one summary line.
    assert_eq!(lines.len(), 82, "{}", out.text);
    assert_eq!(
        *lines.last().unwrap(),
        "diff: 801 lines, omitted: 721, changed: 1-400"
    );
    assert!(out.text.len() < body.len() / 2);
}
