//! The memory journal is written only by `remember`, through
//! the journal's own append. Edit, write, patch, bash, job and test still
//! hit `policy-tamper` on it; `remember` passes on the journal alone.

use std::path::{Path, PathBuf};

use govrun_floor::{Category, Context, MEMORY_JOURNAL, Tier, check};
use serde_json::{Value, json};

fn ctx<'a>(ws: &'a Path, homes: &'a [PathBuf]) -> Context<'a> {
    Context {
        workspace: ws,
        govrun_home: homes,
        home: Some(Path::new("/home/u")),
        egress_allow: &[],
        user_egress_allow: &[],
        acknowledged: &[],
        path_vars: &[],
        write_roots: &[],
        read_roots: &[],
        secret_grants: &[],
    }
}

fn bash_input(cmd: &str) -> Value {
    let argv: Vec<&str> = cmd.split_whitespace().collect();
    json!({ "command": cmd, "argv": argv })
}

#[test]
fn the_agent_still_cannot_write_the_journal_with_edit_write_or_bash() {
    let ws = Path::new("/ws/repo");
    let homes = vec![PathBuf::from("/gh/data")];
    let c = ctx(ws, &homes);
    let journal = ws.join(MEMORY_JOURNAL);
    let j = journal.display().to_string();

    for tool in ["edit", "write", "patch"] {
        let hit = check(tool, &json!({ "path": MEMORY_JOURNAL }), &c).expect(tool);
        assert_eq!(hit.category(), Category::PolicyTamper, "{tool}");
        let hit = check(tool, &json!({ "paths": [j] }), &c).expect(tool);
        assert_eq!(hit.category(), Category::PolicyTamper, "{tool}");
    }
    for tool in ["bash", "job", "test"] {
        for cmd in [
            format!("echo x >> {MEMORY_JOURNAL}"),
            format!("cp /tmp/x {MEMORY_JOURNAL}"),
            format!("tee -a {MEMORY_JOURNAL}"),
        ] {
            let hit = check(tool, &bash_input(&cmd), &c);
            assert!(
                hit.as_ref().is_some_and(|h| h.tier() == Tier::Block),
                "{tool} {cmd}: {hit:?}"
            );
        }
    }

    // `remember` names the journal and passes; any other path does not.
    assert!(check("remember", &json!({ "paths": [j] }), &c).is_none());
    for other in [
        ws.join(".govrun/policy.toml"),
        ws.join(".govrun/memory/digest.md"),
        ws.join("src/main.rs"),
    ] {
        let hit = check(
            "remember",
            &json!({ "paths": [other.display().to_string()] }),
            &c,
        )
        .expect("refused");
        assert_eq!(
            hit.category(),
            Category::PolicyTamper,
            "{}",
            other.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn a_journal_that_is_a_link_elsewhere_is_refused_for_remember() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(ws.join(".govrun/memory")).unwrap();
    let outside = ws.join("elsewhere.txt");
    std::fs::write(&outside, "").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join(MEMORY_JOURNAL)).unwrap();
    let homes: Vec<PathBuf> = Vec::new();
    let c = ctx(&ws, &homes);
    let j = ws.join(MEMORY_JOURNAL).display().to_string();
    let hit = check("remember", &json!({ "paths": [j] }), &c).expect("refused");
    assert_eq!(hit.category(), Category::PolicyTamper);
}
