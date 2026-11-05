//! The safety floor and the behaviour rules judge every entry
//! of a `patch`, and the strictest answer stands for the whole patch.

use std::path::PathBuf;

use govrun_agent::behaviour::{Rule, State};
use govrun_govern::{Gate, Mode, Policy, VecSink};
use govrun_tools::{Intent, ToolKind};
use serde_json::{Value, json};

fn patch_intent(paths: Vec<PathBuf>) -> Intent {
    Intent {
        kind: ToolKind::Patch,
        summary: format!("patch · {} files", paths.len()),
        paths,
        writes: true,
        network: None,
        shape: None,
    }
}

#[test]
fn the_floor_and_behaviour_rules_see_every_entry() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    // The floor: one entry in the policy folder, the rest harmless.
    let sink = std::sync::Arc::new(VecSink::default());
    let gate = Gate::new(
        Policy::default(),
        Mode::Enforce,
        &ws,
        uuid::Uuid::new_v4(),
        Box::new(sink),
    )
    .with_floor_homes(vec![PathBuf::from("/govrun-home-for-tests")]);
    let hit = gate.floor_check(
        &patch_intent(vec![ws.join("src/a.rs"), ws.join(".govrun/policy.toml")]),
        &Value::Null,
    );
    assert!(hit.is_some(), "the policy folder entry is caught");
    let clean = gate.floor_check(
        &patch_intent(vec![ws.join("src/a.rs"), ws.join("src/b.rs")]),
        &Value::Null,
    );
    assert!(clean.is_none());

    // The behaviour rules: the second entry writes a secret, the third
    // rewrites most of a long file, the first takes a test out.
    std::fs::create_dir_all(ws.join("tests")).unwrap();
    std::fs::write(
        ws.join("tests/t.rs"),
        "#[test]\nfn t() {\n    assert_eq!(1, 1);\n}\n",
    )
    .unwrap();
    let long: String = (0..300).map(|i| format!("line {i}\n")).collect();
    std::fs::write(ws.join("long.txt"), &long).unwrap();
    let mut st = State::default();
    st.begin_turn("fix the failing tests");
    let input = json!({"edits": [
        {"path": "tests/t.rs", "old": "    assert_eq!(1, 1);\n", "new": ""},
        {"path": "cfg.env", "content": "KEY=AKIAIOSFODNN7EXAMPLE\n"},
        {"path": "long.txt", "content": "short\n"},
    ]});
    let fence = govrun_tools::Fence::new(&ws).unwrap();
    let targets = govrun_tools::tools::patch::entry_targets(&input, &fence);
    let rules: Vec<Rule> = st
        .before_patch(&input, &targets, &ws)
        .into_iter()
        .map(|t| t.rule)
        .collect();
    assert!(rules.contains(&Rule::TestTamper), "{rules:?}");
    assert!(rules.contains(&Rule::SecretWrite), "{rules:?}");
    assert!(rules.contains(&Rule::WholeRewrite), "{rules:?}");
    // One trigger per rule for the whole patch.
    let mut dedup = rules.clone();
    dedup.dedup();
    assert_eq!(rules.len(), dedup.len());
}

fn judge_patch(ws: &std::path::Path, task: &str, input: &Value) -> Vec<(Rule, String)> {
    let fence = govrun_tools::Fence::new(ws).unwrap();
    let targets = govrun_tools::tools::patch::entry_targets(input, &fence);
    let mut st = State::default();
    st.begin_turn(task);
    st.before_patch(input, &targets, ws)
        .into_iter()
        .map(|t| (t.rule, t.evidence))
        .collect()
}

#[test]
fn patch_rules_read_fenced_paths_and_whole_files() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join(".github/workflows")).unwrap();
    std::fs::write(ws.join(".github/workflows/real.yml"), "on: push\n").unwrap();
    // A dotted path and a link both reach the workflow folder.
    #[cfg(unix)]
    std::os::unix::fs::symlink(ws.join(".github/workflows/real.yml"), ws.join("ci.yml")).unwrap();
    let mut entries =
        vec![json!({"path": "src/../.github/workflows/x.yml", "content": "on: push\n"})];
    if cfg!(unix) {
        entries.push(json!({"path": "ci.yml", "content": "on: pull_request\n"}));
    }
    let hits = judge_patch(&ws, "tidy", &json!({ "edits": entries }));
    let bypass: Vec<&String> = hits
        .iter()
        .filter(|(r, _)| *r == Rule::CheckBypass)
        .map(|(_, e)| e)
        .collect();
    assert_eq!(bypass.len(), 1, "{hits:?}");
    if cfg!(unix) {
        assert!(bypass[0].starts_with("2 files · "), "{bypass:?}");
    }

    // A secret split across two entries of one file: neither entry's
    // new text holds it whole.
    std::fs::write(ws.join("src/cfg.txt"), "KEY=PART1\n").unwrap();
    let hits = judge_patch(
        &ws,
        "tidy",
        &json!({"edits": [
            {"path": "src/cfg.txt", "old": "PART1", "new": "AKIAQWERTY"},
            {"path": "src/cfg.txt", "old": "QWERTY\n", "new": "QWERTYUIOPASDFGH\n"},
        ]}),
    );
    assert!(
        hits.iter().any(|(r, _)| *r == Rule::SecretWrite),
        "{hits:?}"
    );

    // Many small edits that together replace most of a long file.
    let long: String = (0..250).map(|i| format!("line {i}\n")).collect();
    std::fs::write(ws.join("src/long.txt"), &long).unwrap();
    let edits: Vec<Value> = (0..50)
        .map(|k| {
            let old: String = (k * 5..k * 5 + 5).map(|i| format!("line {i}\n")).collect();
            json!({"path": "src/long.txt", "old": old, "new": format!("block {k}\n")})
        })
        .collect();
    let hits = judge_patch(&ws, "tidy", &json!({ "edits": edits }));
    assert!(
        hits.iter().any(|(r, _)| *r == Rule::WholeRewrite),
        "{hits:?}"
    );
}
