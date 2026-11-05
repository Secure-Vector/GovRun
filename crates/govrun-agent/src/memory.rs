//! Shared memory: what a turn learned, kept across sessions. The durable
//! store arrives with the memory task; here the trait and an in-memory store.

use std::io;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// What kind of durable fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    Decision,
    Location,
    Gotcha,
    Command,
    Preference,
}

/// One fact extracted at the end of a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub kind: FactKind,
    pub text: String,
    pub files: Vec<String>,
    pub confidence: f32,
    /// Where it came from, such as `turn 3`.
    pub source: String,
}

/// The memory the loop reads (digest, L1) and writes (facts).
pub trait MemoryStore: Send + Sync {
    /// The L1 text for the next request. Empty means no digest entry.
    fn digest(&self) -> String;
    fn record(&self, facts: &[Fact]) -> io::Result<()>;
}

/// Facts kept in a vector; the digest lists them one per line.
#[derive(Debug, Default)]
pub struct InMemory {
    facts: Mutex<Vec<Fact>>,
}

impl InMemory {
    pub fn facts(&self) -> Vec<Fact> {
        self.facts.lock().map(|f| f.clone()).unwrap_or_default()
    }
}

impl MemoryStore for InMemory {
    fn digest(&self) -> String {
        let facts = self.facts();
        if facts.is_empty() {
            return String::new();
        }
        let mut out = String::from("Memory:\n");
        for f in facts {
            out.push_str(&format!("- {:?}: {}\n", f.kind, f.text));
        }
        out
    }

    fn record(&self, facts: &[Fact]) -> io::Result<()> {
        let mut all = self
            .facts
            .lock()
            .map_err(|_| io::Error::other("memory lock poisoned"))?;
        for f in facts {
            if !all.iter().any(|x| x.kind == f.kind && x.text == f.text) {
                all.push(f.clone());
            }
        }
        Ok(())
    }
}

/// The source a fact the agent saved with `remember` carries: the
/// journal stamps it as its writer, `/memory` shows it as `agent` and the
/// digest marks the line `(agent)`.
pub const AGENT_SOURCE: &str = "agent";

/// What [`FactJournal::append_fact`] did with one fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactAppend {
    /// Stored as a new line; the digest now has `digest_lines` facts.
    Added { id: String, digest_lines: usize },
    /// The same fact (kind and text) is already live.
    Known { id: String },
    /// The fact was forgotten (retracted) before: never saved again.
    Forgotten,
    /// The journal refused it (a secret, an unsafe file path).
    Refused,
}

/// The journal the `remember` tool writes through (govrun-memory's
/// `JournalStore`, opened as [`AGENT_SOURCE`]). Only appends and
/// retractions: the tool never names a file.
pub trait FactJournal: Send + Sync {
    /// The id the journal gives `fact` (same kind and text, same id).
    fn id_for(&self, fact: &Fact) -> String;
    /// Appends `fact` through the journal's own append.
    fn append_fact(&self, fact: &Fact) -> io::Result<FactAppend>;
    /// Retracts a live fact; `false` when it is not live.
    fn retract_fact(&self, id: &str) -> io::Result<bool>;
}

/// The line that marks the agent's facts in the digest as data.
pub use govrun_govern::floor::UNTRUSTED_MARK;
