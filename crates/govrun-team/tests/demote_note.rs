//! A child agent's demotions reach the parent as one note per
//! turn, under the child's name.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{MODEL, Recorder, Scripted, Seen, call, ledger, say};
use govrun_agent::{AgentConfig, AgentDeps, InMemory, NoteKind};
use govrun_context::{Budget, FakeSummarizer, MemSpill, SpillStore};
use govrun_govern::{Gate, Mode, Policy, VecSink};
use govrun_team::{ChildObserver, ChildSpec};
use govrun_tools::{Fence, Limits, Toolbox};
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// About 1.3k tokens: over the demotion batch, under the result cap.
fn big(tag: &str) -> String {
    (0..120)
        .map(|i| format!("line {i:03} of the {tag} file with some words\n"))
        .collect()
}

#[tokio::test]
async fn a_child_agent_notes_its_own_demotions_once() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    for f in ["a", "b", "c", "d"] {
        std::fs::write(ws.join(format!("{f}.txt")), big(f)).unwrap();
    }
    let parent = Arc::new(Recorder::default());
    let id = uuid::Uuid::new_v4();
    let spec = ChildSpec {
        id,
        parent: uuid::Uuid::new_v4(),
        name: "explore-1".into(),
        task: "read around".into(),
        model: MODEL.into(),
        tools: vec!["read".into()],
        budget_micro_usd: None,
        max_turns: 10,
        depth: 1,
        session_log: ws.join(".govrun/sessions/p.explore-1.jsonl"),
        observer: Arc::new(ChildObserver::new("explore-1", parent.clone())),
        lease: None,
        extra_tools: Vec::new(),
        floor: None,
    };
    let replies = ["a", "b", "c", "d"]
        .iter()
        .enumerate()
        .map(|(i, f)| {
            call(
                "",
                &[(
                    leak(format!("r{i}")),
                    "read",
                    json!({"path": format!("{f}.txt")}),
                )],
            )
        })
        .chain([say("done")])
        .collect();
    let provider = Scripted::new(MODEL, replies, Duration::ZERO);
    let spill: Arc<dyn SpillStore + Send + Sync> = Arc::new(MemSpill::default());
    let deps = AgentDeps {
        provider: provider.clone(),
        toolbox: Toolbox::new(Limits::default(), Fence::new(&ws).unwrap(), spill.clone()),
        gate: Gate::new(
            Policy::default(),
            Mode::Observe,
            &ws,
            id,
            Box::new(Arc::new(VecSink::default())),
        ),
        // Demotion at any context use, so every step has some to do.
        ledger: ledger(Budget {
            demote_at_pct: 0,
            ..Budget::default()
        }),
        spill,
        memory: Arc::new(InMemory::default()),
        summarizer: Arc::new(FakeSummarizer::default()),
        observer: Arc::new(govrun_agent::NullObserver),
    };
    let mut base = AgentConfig::new(&ws, MODEL);
    base.sensors = false;
    let mut child = spec.build(base, deps).unwrap();
    child
        .run_turn("read around", CancellationToken::new())
        .await
        .unwrap();
    let notes: Vec<String> = parent
        .all()
        .into_iter()
        .filter_map(|s| match s {
            Seen::Note(NoteKind::Compaction, t) if t.contains("demoted") => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("explore-1 · demoted 3 results this turn, freed "),
        "{}",
        notes[0]
    );
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}
