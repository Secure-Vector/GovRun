//! JournalStore behaviour: the public API contract in the task spec, run
//! fully offline against a `tempfile` workspace.

use std::fs;
use std::sync::Arc;
use std::thread;

use govrun_memory::{Fact, FactKind, JournalStore};
use tempfile::tempdir;

fn fact(kind: FactKind, text: &str) -> Fact {
    fact_with(kind, text, vec![], 0.8)
}

fn fact_with(kind: FactKind, text: &str, files: Vec<&str>, confidence: f32) -> Fact {
    Fact {
        kind,
        text: text.to_string(),
        files: files.into_iter().map(String::from).collect(),
        confidence,
        source: "test".to_string(),
    }
}

#[test]
fn open_creates_folder_and_empty_digest() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    assert!(ws.path().join(".govrun/memory/journal.jsonl").exists());
    assert!(ws.path().join(".govrun/memory/digest.md").exists());
    let digest = store.digest().unwrap();
    assert!(digest.starts_with("# Memory digest"));
    assert!(digest.contains("0 facts, 0 retracted"));
}

#[test]
fn append_and_all_round_trip() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let report = store
        .append(&[fact(FactKind::Decision, "use a map for lookups")])
        .unwrap();
    assert_eq!((report.added, report.skipped, report.refused), (1, 0, 0));
    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "use a map for lookups");
    assert_eq!(all[0].source.agent, "main");
    assert_eq!(all[0].source.session, "s1");
}

#[test]
fn dedup_by_id_skips_exact_repeats() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Gotcha, "flaky test on CI")])
        .unwrap();
    let report = store
        .append(&[fact(FactKind::Gotcha, "flaky test on CI")])
        .unwrap();
    assert_eq!((report.added, report.skipped), (0, 1));
    assert_eq!(store.all().unwrap().len(), 1);
}

#[test]
fn retract_and_supersede_hide_from_all_and_digest() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "decision one")])
        .unwrap();
    let id = store.all().unwrap()[0].id.clone();

    assert!(store.retract(&id).unwrap());
    assert!(store.all().unwrap().is_empty());
    assert!(!store.digest().unwrap().contains("decision one"));
    // retracting again: already gone from live facts.
    assert!(!store.retract(&id).unwrap());

    store
        .append(&[fact(FactKind::Decision, "decision two")])
        .unwrap();
    let id2 = store.all().unwrap()[0].id.clone();
    let new_id = store
        .supersede(&id2, fact(FactKind::Decision, "decision two, revised"))
        .unwrap();
    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, new_id);
    assert_eq!(all[0].text, "decision two, revised");
    let digest = store.digest().unwrap();
    assert!(digest.contains("decision two, revised"));
    assert_eq!(digest.matches("decision two").count(), 1);
}

#[test]
fn digest_ordering_grouping_and_determinism() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[
            fact(FactKind::Command, "cargo test (verified)"),
            fact(FactKind::Decision, "use a map"),
            fact(FactKind::Location, "src/a.rs: entry point"),
            fact(FactKind::Gotcha, "flaky on CI"),
            fact(FactKind::Preference, "prefer tabs"),
        ])
        .unwrap();
    let d1 = store.digest().unwrap();
    let d2 = store.digest().unwrap();
    assert_eq!(d1, d2, "same journal must render byte-identical digests");

    let decision_at = d1.find("use a map").unwrap();
    let location_at = d1.find("entry point").unwrap();
    let gotcha_at = d1.find("flaky on CI").unwrap();
    let command_at = d1.find("cargo test").unwrap();
    let preference_at = d1.find("prefer tabs").unwrap();
    assert!(decision_at < location_at);
    assert!(location_at < gotcha_at);
    assert!(gotcha_at < command_at);
    assert!(command_at < preference_at);
}

#[test]
fn digest_trims_oldest_first_under_the_cap() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    // Each fact's text is long enough that a couple hundred blow the
    // ~7 000 char (2 000 token) cap comfortably.
    let long = "x".repeat(200);
    let facts: Vec<Fact> = (0..200)
        .map(|i| fact(FactKind::Decision, &format!("fact {i} {long}")))
        .collect();
    store.append(&facts).unwrap();
    let digest = store.digest().unwrap();
    assert!(digest.chars().count() <= 7_000);
    // Newest facts win: the last fact appended must survive the trim, the
    // first must not.
    assert!(digest.contains("fact 199 "));
    assert!(!digest.contains("fact 0 "));
}

#[test]
fn low_confidence_excluded_from_digest_but_kept_in_journal() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact_with(FactKind::Decision, "a shaky guess", vec![], 0.2)])
        .unwrap();
    assert_eq!(store.all().unwrap().len(), 1);
    assert!(!store.digest().unwrap().contains("a shaky guess"));
}

#[test]
fn truncated_last_line_is_tolerated() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "kept fact")])
        .unwrap();
    let path = ws.path().join(".govrun/memory/journal.jsonl");
    let mut content = fs::read_to_string(&path).unwrap();
    content.push_str("{\"id\":\"deadbeef\",\"kind\":\"decision\",\"text\":\"cut o");
    fs::write(&path, content).unwrap();

    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "kept fact");
}

#[test]
fn stale_finds_a_fact_pointing_at_a_deleted_file() {
    let ws = tempdir().unwrap();
    fs::write(ws.path().join("present.rs"), "// still here").unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[
            fact_with(
                FactKind::Location,
                "present.rs: entry point",
                vec!["present.rs"],
                0.8,
            ),
            fact_with(
                FactKind::Location,
                "gone.rs: removed helper",
                vec!["gone.rs"],
                0.8,
            ),
        ])
        .unwrap();
    let stale = store.stale(ws.path()).unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].text, "gone.rs: removed helper");
}

#[test]
fn lock_timeout_returns_would_block() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let lock_path = ws.path().join(".govrun/memory/.lock");
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let mut rw = fd_lock::RwLock::new(held);
    let _guard = rw.write().unwrap();

    let err = store
        .append(&[fact(FactKind::Decision, "blocked")])
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn concurrent_appends_lose_nothing() {
    let ws = tempdir().unwrap();
    let store = Arc::new(JournalStore::open(ws.path(), "main", "s1").unwrap());
    let mut handles = Vec::new();
    for t in 0..8 {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for i in 0..8 {
                store
                    .append(&[fact(FactKind::Decision, &format!("thread {t} fact {i}"))])
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let all = store.all().unwrap();
    assert_eq!(all.len(), 64, "every line from every thread must survive");

    // Every raw line must be individually parseable: no interleaving.
    let path = ws.path().join(".govrun/memory/journal.jsonl");
    let content = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 64);
    for line in &lines {
        serde_json::from_str::<serde_json::Value>(line).expect("each line parses on its own");
    }
}

#[test]
fn secret_shaped_fact_is_refused() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let report = store
        .append(&[fact(
            FactKind::Command,
            "export ANTHROPIC_API_KEY=sk-ant-abcdefghijklmnop0123",
        )])
        .unwrap();
    assert_eq!((report.added, report.refused), (0, 1));
    assert!(store.all().unwrap().is_empty());
}

#[test]
fn memory_store_impl_works_through_dyn_trait() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let dynstore: Arc<dyn govrun_agent::MemoryStore> = Arc::new(store);

    assert_eq!(dynstore.digest(), dynstore.digest());
    dynstore
        .record(&[fact(FactKind::Decision, "recorded via the trait")])
        .unwrap();
    assert!(dynstore.digest().contains("recorded via the trait"));
}

#[test]
fn torn_last_line_mid_utf8_is_tolerated() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "kept fact")])
        .unwrap();
    let path = ws.path().join(".govrun/memory/journal.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    // A JSON-shaped prefix cut after the first two of a euro sign's three
    // UTF-8 bytes: an invalid, torn multi-byte tail with no trailing
    // newline. Reading this must never panic on invalid UTF-8.
    bytes.extend_from_slice(b"{\"id\":\"deadbeef\",\"text\":\"price \xE2\x82");
    fs::write(&path, &bytes).unwrap();

    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "kept fact");
    let digest = store.digest().unwrap();
    assert!(digest.contains("kept fact"));
    assert!(store.retract(&all[0].id).unwrap());
}

#[test]
fn append_after_torn_tail_self_heals_and_keeps_old_lines() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[
            fact(FactKind::Decision, "first"),
            fact(FactKind::Decision, "second"),
        ])
        .unwrap();
    let path = ws.path().join(".govrun/memory/journal.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"id\":\"torn\",\"text\":\"cut off mid valu");
    fs::write(&path, &bytes).unwrap();

    let report = store.append(&[fact(FactKind::Decision, "third")]).unwrap();
    assert_eq!(report.added, 1);

    let all = store.all().unwrap();
    let texts: Vec<&str> = all.iter().map(|j| j.text.as_str()).collect();
    assert_eq!(texts, ["first", "second", "third"]);

    let final_bytes = fs::read(&path).unwrap();
    let final_text = String::from_utf8_lossy(&final_bytes);
    let third_line = final_text
        .split('\n')
        .find(|l| l.contains("\"third\""))
        .expect("the new fact is on its own line");
    serde_json::from_str::<serde_json::Value>(third_line).expect("well-formed JSON");
}

#[test]
fn relearning_a_retracted_fact_is_stored_again() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Gotcha, "flaky on CI")])
        .unwrap();
    let id = store.all().unwrap()[0].id.clone();
    assert!(store.retract(&id).unwrap());
    assert!(store.all().unwrap().is_empty());

    let report = store
        .append(&[fact(FactKind::Gotcha, "flaky on CI")])
        .unwrap();
    assert_eq!(
        report.added, 1,
        "a fact learned again after retraction must be stored, not skipped"
    );
    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, id, "same kind+text always hashes to the same id");
    assert!(!all[0].retracted);
}

#[test]
fn supersede_rejects_self_and_unknown_old_id() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "original")])
        .unwrap();
    let id = store.all().unwrap()[0].id.clone();

    let err = store
        .supersede("not-a-real-id", fact(FactKind::Decision, "replacement"))
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

    // Same kind+text as the target hashes to the same id: a self-supersede.
    let err2 = store
        .supersede(&id, fact(FactKind::Decision, "original"))
        .unwrap_err();
    assert_eq!(err2.kind(), std::io::ErrorKind::InvalidInput);

    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, id);
}

#[test]
fn digest_trim_at_scale_is_fast() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let long = "y".repeat(50);
    let facts: Vec<Fact> = (0..3000)
        .map(|i| fact(FactKind::Decision, &format!("fact {i} {long}")))
        .collect();
    store.append(&facts).unwrap();

    let start = std::time::Instant::now();
    let digest = store.digest().unwrap();
    let elapsed = start.elapsed();

    assert!(digest.chars().count() <= 7_000);
    // Loose for a debug build on a loaded host; a quadratic trim would
    // still take far longer.
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "single-pass trim over 3 000 facts took {elapsed:?}"
    );
}

#[test]
fn digest_line_neutralizes_injected_newlines() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(
            FactKind::Decision,
            "legit text\n# Injected heading\n- fake bullet",
        )])
        .unwrap();
    let digest = store.digest().unwrap();

    assert!(!digest.lines().any(|l| l == "# Injected heading"));
    assert!(digest.contains("legit text # Injected heading - fake bullet"));
}

#[test]
fn append_refuses_unsafe_file_paths() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let report = store
        .append(&[
            fact_with(FactKind::Location, "abs path", vec!["/etc/passwd"], 0.8),
            fact_with(FactKind::Location, "escape", vec!["../../secret.env"], 0.8),
            fact_with(FactKind::Location, "fine", vec!["src/ok.rs"], 0.8),
        ])
        .unwrap();
    assert_eq!((report.added, report.refused), (1, 2));
    let all = store.all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].text, "fine");
}

#[test]
fn stale_ignores_unsafe_file_entries_in_raw_journal() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let path = ws.path().join(".govrun/memory/journal.jsonl");
    let line = serde_json::json!({
        "id": "raw1",
        "kind": "location",
        "text": "crafted",
        "files": ["../../etc/passwd"],
        "confidence": 0.8,
        "source": {"agent": "main", "session": "s1"},
        "ts": "2026-01-01T00:00:00Z",
        "supersedes": null,
        "retracted": false
    });
    fs::write(&path, format!("{line}\n")).unwrap();

    let stale = store.stale(ws.path()).unwrap();
    assert!(
        stale.is_empty(),
        "an unsafe file entry must not be followed to decide staleness"
    );
}

#[test]
fn secret_in_a_file_entry_is_refused() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let report = store
        .append(&[fact_with(
            FactKind::Command,
            "innocuous text",
            vec!["ghp_abcdefghijklmnopqrstuvwxyz0123456789"],
            0.8,
        )])
        .unwrap();
    assert_eq!((report.added, report.refused), (0, 1));
}

#[test]
fn digest_unchanged_skips_rewrite() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "steady fact")])
        .unwrap();
    let digest_path = ws.path().join(".govrun/memory/digest.md");
    let mtime1 = fs::metadata(&digest_path).unwrap().modified().unwrap();

    store.digest().unwrap();
    store.digest().unwrap();
    let mtime2 = fs::metadata(&digest_path).unwrap().modified().unwrap();
    assert_eq!(
        mtime1, mtime2,
        "an unchanged journal must not rewrite digest.md"
    );
}

#[test]
fn record_and_digest_handle_lock_timeout_through_the_trait() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    let dynstore: Arc<dyn govrun_agent::MemoryStore> = Arc::new(store);

    let lock_path = ws.path().join(".govrun/memory/.lock");
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let mut rw = fd_lock::RwLock::new(held);
    let _guard = rw.write().unwrap();

    let err = dynstore
        .record(&[fact(FactKind::Decision, "blocked")])
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

    assert_eq!(dynstore.digest(), "");
}

#[cfg(unix)]
#[test]
fn unix_files_are_created_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store
        .append(&[fact(FactKind::Decision, "secretish")])
        .unwrap();

    for name in [
        ".govrun/memory/journal.jsonl",
        ".govrun/memory/digest.md",
        ".govrun/memory/.lock",
    ] {
        let mode = fs::metadata(ws.path().join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name} must be created 0600");
    }
}

#[cfg(unix)]
#[test]
fn unix_memory_dir_is_created_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tempdir().unwrap();
    JournalStore::open(ws.path(), "main", "s1").unwrap();
    let mode = fs::metadata(ws.path().join(".govrun/memory"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700, ".govrun/memory must be created 0700");
}

#[test]
fn reappending_a_superseded_fact_shows_it_and_the_superseder() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store.append(&[fact(FactKind::Decision, "fact A")]).unwrap();
    let id_a = store.all().unwrap()[0].id.clone();
    let id_b = store
        .supersede(&id_a, fact(FactKind::Decision, "fact B"))
        .unwrap();
    assert_eq!(store.all().unwrap().len(), 1, "A starts out hidden by B");

    // Re-learn A's original content.
    let report = store.append(&[fact(FactKind::Decision, "fact A")]).unwrap();
    assert_eq!(report.added, 1);

    let all = store.all().unwrap();
    let ids: Vec<&str> = all.iter().map(|j| j.id.as_str()).collect();
    assert!(ids.contains(&id_a.as_str()), "A must be visible again");
    assert!(ids.contains(&id_b.as_str()), "B must remain visible");
    assert_eq!(all.len(), 2);
}

#[test]
fn supersede_cycle_resolves_to_the_newest_claim_not_both_hidden() {
    let ws = tempdir().unwrap();
    let store = JournalStore::open(ws.path(), "main", "s1").unwrap();
    store.append(&[fact(FactKind::Decision, "fact A")]).unwrap();
    let id_a = store.all().unwrap()[0].id.clone();
    let id_b = store
        .supersede(&id_a, fact(FactKind::Decision, "fact B"))
        .unwrap();
    assert_eq!(store.all().unwrap().len(), 1);

    // Close the loop: supersede B with content whose text equals A's
    // original text, so the new fact's content-derived id is A's id again.
    let new_id = store
        .supersede(&id_b, fact(FactKind::Decision, "fact A"))
        .unwrap();
    assert_eq!(new_id, id_a);

    let all = store.all().unwrap();
    let ids: Vec<&str> = all.iter().map(|j| j.id.as_str()).collect();
    // Never both hidden, never both visible: the newer claim (A
    // superseding B) wins deterministically.
    assert_eq!(ids, [id_a.as_str()]);
}
