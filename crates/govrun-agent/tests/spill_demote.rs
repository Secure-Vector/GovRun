//! Stubs name the spill file that exists, a re-read from a spill
//! lands, and demotion waits for context use with one note per turn.

mod common;

use std::sync::Arc;

use common::*;
use govrun_agent::NoteKind;
use govrun_context::{Budget, DirSpill, SpillStore};
use govrun_provider::Request;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

/// About 1.3k tokens: over the demotion batch, under the result cap.
fn big(tag: &str) -> String {
    (0..120)
        .map(|i| format!("line {i:03} of the {tag} file with some words\n"))
        .collect()
}

/// Demotion at any context use, as the batch rule alone did.
fn eager() -> Budget {
    Budget {
        demote_at_pct: 0,
        ..Budget::default()
    }
}

/// Every `full output: read <path>` path the request shows the model.
fn stub_paths(r: &Request) -> Vec<String> {
    let all = format!("{:?}", r.messages);
    all.split("full output: read ")
        .skip(1)
        .map(|s| {
            s.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '-' | '_'))
                .collect::<String>()
                .trim_end_matches('.')
                .to_string()
        })
        .collect()
}

fn dir_spill(rig: &Rig) -> Arc<dyn SpillStore + Send + Sync> {
    Arc::new(DirSpill::new(rig.ws.join(".govrun/spill")).unwrap())
}

fn demotion_notes(rig: &Rig) -> Vec<String> {
    rig.observer
        .notes(NoteKind::Compaction)
        .into_iter()
        .filter(|n| n.contains("demoted"))
        .collect()
}

#[tokio::test]
async fn the_stub_names_the_file_that_exists() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "big.txt")])),
        Ok(tools("", &[read("r2", "small.txt")])),
        Ok(text("done")),
    ]);
    rig.file("big.txt", &big("big"));
    rig.file("small.txt", "small\n");
    let mut agent = rig.agent(Setup {
        spill: Some(dir_spill(&rig)),
        budget: eager(),
        ..Setup::default()
    });
    agent.run_turn("read two", go()).await.unwrap();
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 3);
    let paths = stub_paths(&reqs[2]);
    assert_eq!(paths.len(), 1, "the big result is a stub: {paths:?}");
    let path = &paths[0];
    // In the session's own folder, and the file is there.
    let rel = path.strip_prefix(".govrun/spill/").unwrap();
    assert_eq!(rel.split('/').count(), 2, "{path}");
    assert!(rig.ws.join(path).is_file(), "{path} is not on disk");
}

#[tokio::test]
async fn the_no_reread_rewrite_reads_a_path_that_exists() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "big.txt")])),
        Ok(tools("", &[read("r2", "small.txt")])),
        Ok(tools("", &[read("r3", "big.txt")])),
        Ok(text("done")),
    ]);
    rig.file("big.txt", &big("big"));
    rig.file("small.txt", "small\n");
    let mut agent = rig.agent(Setup {
        spill: Some(dir_spill(&rig)),
        budget: eager(),
        ..Setup::default()
    });
    agent.run_turn("read and read again", go()).await.unwrap();
    let reqs = rig.provider.requests();
    assert_eq!(reqs.len(), 4);
    let results = last_user_results(&reqs[3]);
    let (_, content, is_error) = results.iter().find(|(id, _, _)| id == "r3").unwrap();
    assert!(!is_error, "{content}");
    assert!(content.contains("line 119 of the big file"), "{content}");
    // The rewrite went to the spill file in the session folder.
    let lines = format!("{:?}", agent.session().lines().unwrap());
    assert!(
        lines.contains("from its spill"),
        "the re-read was not rewritten"
    );
}

#[tokio::test]
async fn one_demotion_note_per_turn() {
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "a.txt")])),
        Ok(tools("", &[read("r2", "b.txt")])),
        Ok(tools("", &[read("r3", "c.txt")])),
        Ok(tools("", &[read("r4", "d.txt")])),
        Ok(text("done")),
        Ok(tools("", &[read("r5", "e.txt")])),
        Ok(tools("", &[read("r6", "f.txt")])),
        Ok(text("done again")),
    ]);
    for f in ["a", "b", "c", "d", "e", "f"] {
        rig.file(&format!("{f}.txt"), &big(f));
    }
    let mut agent = rig.agent(Setup {
        budget: eager(),
        ..Setup::default()
    });
    agent.run_turn("read four", go()).await.unwrap();
    let notes = demotion_notes(&rig);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        // Three results were seen before the last step (the fourth is
        // seen by the closing answer): three steps demoted, one note.
        notes[0].starts_with("demoted 3 results this turn, freed "),
        "{}",
        notes[0]
    );
    assert!(notes[0].ends_with(" tokens"), "{}", notes[0]);
    // The next turn gets its own single note.
    agent.run_turn("read two more", go()).await.unwrap();
    let notes = demotion_notes(&rig);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[1].starts_with("demoted "), "{}", notes[1]);
    assert!(notes[1].contains(" this turn, freed "), "{}", notes[1]);
}

#[tokio::test]
async fn at_low_context_use_results_stay_and_nothing_is_noted() {
    // The common case: a few reads at a few percent of a 200k window.
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "a.txt")])),
        Ok(tools("", &[read("r2", "b.txt")])),
        Ok(tools("", &[read("r3", "c.txt")])),
        Ok(text("done")),
    ]);
    for f in ["a", "b", "c"] {
        rig.file(&format!("{f}.txt"), &big(f));
    }
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read three", go()).await.unwrap();
    assert!(demotion_notes(&rig).is_empty());
    let reqs = rig.provider.requests();
    let last = format!("{:?}", reqs[3].messages);
    for f in ["a", "b", "c"] {
        assert!(
            last.contains(&format!("line 119 of the {f} file")),
            "{f} was demoted"
        );
    }
}

#[tokio::test]
async fn a_long_file_read_at_low_use_stays_in_context() {
    // About 9k tokens of plain text, read at a few percent of the window.
    let large: String = (0..800)
        .map(|i| format!("row {i:04} of the large file, plain words only\n"))
        .collect();
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "small.txt")])),
        Ok(tools("", &[read("r2", "large.txt")])),
        Ok(tools("", &[read("r3", "other.txt")])),
        Ok(tools("", &[read("r4", "more.txt")])),
        Ok(text("done")),
    ]);
    rig.file("small.txt", &big("small"));
    rig.file("large.txt", &large);
    rig.file("other.txt", &big("other"));
    rig.file("more.txt", "more\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("read", go()).await.unwrap();
    // `read` of a long file returns its outline and a first window, under
    // the result cap: nothing large reaches the context, nothing moves.
    assert!(demotion_notes(&rig).is_empty());
    let reqs = rig.provider.requests();
    let last = format!("{:?}", reqs[4].messages);
    assert!(stub_paths(&reqs[4]).is_empty());
    assert!(
        last.contains("line 119 of the small file"),
        "small was demoted"
    );
}

#[tokio::test]
async fn a_large_command_output_at_low_use_is_stubbed_once() {
    let large: String = (0..800)
        .map(|i| format!("row {i:04} of the large file, plain words only\n"))
        .collect();
    let rig = Rig::new(vec![
        Ok(tools("", &[read("r1", "small.txt")])),
        Ok(tools(
            "",
            &[(
                "b1",
                "bash",
                serde_json::json!({"command": "cat large.txt"}),
            )],
        )),
        Ok(tools("", &[read("r3", "other.txt")])),
        Ok(tools("", &[read("r4", "more.txt")])),
        Ok(text("done")),
    ]);
    rig.file("small.txt", &big("small"));
    rig.file("large.txt", &large);
    rig.file("other.txt", &big("other"));
    rig.file("more.txt", "more\n");
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("look", go()).await.unwrap();
    // The 9k-token output was trimmed live to its head and tail; its full
    // size makes it large, so it alone is stubbed, once.
    let notes = demotion_notes(&rig);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("demoted 1 result this turn"),
        "{}",
        notes[0]
    );
    let reqs = rig.provider.requests();
    assert_eq!(stub_paths(&reqs[4]).len(), 1);
    let last = format!("{:?}", reqs[4].messages);
    assert!(
        last.contains("line 119 of the small file"),
        "small was demoted"
    );
    assert!(
        last.contains("line 119 of the other file"),
        "other was demoted"
    );
}
