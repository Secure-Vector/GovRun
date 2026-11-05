//! The `note` tool (the write strategy): the model keeps durable working
//! notes that survive compaction verbatim. The tool only edits the shared
//! note book; the agent puts the book into the ledger (L2, after the
//! summary) and into `.govrun/notes/<session>.md` after each call.

use std::sync::{Arc, Mutex};

use govrun_context::{NoteBook, valid_key};
use govrun_provider::ToolSpec;
use govrun_tools::{Fence, Intent, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome};
use serde::Deserialize;
use serde_json::json;

/// The tool's name.
pub const NOTE_TOOL: &str = "note";

/// What the model reads about the tool.
pub const NOTE_SPEC: &str = "Keep a short working note that stays in your context for the rest of \
the task, verbatim, even after older turns are compacted away. Use it after a long read (write down \
the lines and facts you will need, not the whole file), before work that may push old turns out, \
and to record decisions and why. `text` is one line (at most 300 characters); a `key` replaces the \
note with the same key; `{key, clear: true}` removes it. At most 40 notes: the oldest fold into one.";

#[derive(Debug, Deserialize)]
struct Input {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    clear: bool,
}

fn parse(call: &ToolCall) -> Result<Input, ToolError> {
    serde_json::from_value(call.input.clone()).map_err(|e| ToolError::BadInput(e.to_string()))
}

/// Why a note could not be cleared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    /// The key breaks the key rule.
    BadKey(String),
    /// No note has this key.
    NotFound(String),
}

impl std::fmt::Display for NoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoteError::BadKey(why) => f.write_str(why),
            NoteError::NotFound(key) => write!(f, "no note {key}"),
        }
    }
}

impl std::error::Error for NoteError {}

/// Clears `key` from the book: redacted, held to the key rule, then
/// removed; the path the tool's `clear` and [`crate::Agent::clear_note`]
/// share.
pub(crate) fn clear_in(notes: &Notes, key: &str) -> Result<(), NoteError> {
    let (clean, _) = govrun_tools::secrets::redact(key);
    let key = valid_key(&clean).map_err(NoteError::BadKey)?.to_string();
    let mut book = notes.lock().unwrap_or_else(|e| e.into_inner());
    if book.clear(&key) {
        Ok(())
    } else {
        Err(NoteError::NotFound(key))
    }
}

/// The shared note book behind the tool.
pub type Notes = Arc<Mutex<NoteBook>>;

pub struct NoteTool(pub Notes);

impl NoteTool {
    fn book(&self) -> std::sync::MutexGuard<'_, NoteBook> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn outcome(text: String) -> ToolOutcome {
    ToolOutcome {
        summary: text.clone(),
        bytes: text.len(),
        text,
        files_touched: Vec::new(),
        duration: std::time::Duration::ZERO,
        redactions: 0,
        shape: None,
        redirects: Vec::new(),
        change: None,
        image: None,
    }
}

#[async_trait::async_trait]
impl Tool for NoteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NOTE_TOOL.into(),
            description: NOTE_SPEC.into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "the note, one line" },
                    "key": { "type": "string", "description": "optional name; replaces the note with the same key" },
                    "clear": { "type": "boolean", "description": "remove the note with this key" }
                }
            }),
            cache: true,
        }
    }

    fn intent(&self, call: &ToolCall, _fence: &Fence) -> Result<Intent, ToolError> {
        let input = parse(call)?;
        let summary = match (&input.key, input.clear) {
            (Some(k), true) => format!("clear note {k}"),
            (Some(k), false) => format!("note {k}"),
            (None, _) => "note".to_string(),
        };
        Ok(Intent {
            kind: ToolKind::Todo,
            paths: Vec::new(),
            writes: false,
            network: None,
            shape: None,
            summary,
        })
    }

    async fn run(&self, call: &ToolCall, _cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input = parse(call)?;
        // Keys reach the context and disk too: redacted, then held to the
        // plain key rule (a redaction marker fails it).
        let key = match input.key.as_deref() {
            Some(k) => {
                let (clean, _) = govrun_tools::secrets::redact(k);
                Some(valid_key(&clean).map_err(ToolError::BadInput)?.to_string())
            }
            None => None,
        };
        let mut book = self.book();
        if input.clear {
            let Some(key) = key else {
                return Err(ToolError::BadInput("clear needs a key".into()));
            };
            if !book.clear(&key) {
                return Err(ToolError::BadInput(NoteError::NotFound(key).to_string()));
            }
            return Ok(outcome(format!(
                "cleared note {key} · {} notes",
                book.len()
            )));
        }
        let text = input.text.unwrap_or_default();
        if text.trim().is_empty() {
            return Err(ToolError::BadInput("text is empty".into()));
        }
        // Notes reach disk: never with a secret in them.
        let (clean, _) = govrun_tools::secrets::redact(&text);
        let folded = book
            .write(key.as_deref(), &clean)
            .map_err(ToolError::BadInput)?;
        let mut line = format!("noted · {} notes", book.len());
        if folded > 0 {
            line.push_str(&format!(" · folded {folded} earlier notes"));
        }
        Ok(outcome(line))
    }
}

impl crate::Agent {
    /// `.govrun/notes/<session>.md`, named after the session log.
    pub(crate) fn notes_path(&self) -> std::path::PathBuf {
        let stem = self
            .session
            .path()
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "session".to_string());
        self.cfg
            .workspace
            .join(".govrun")
            .join("notes")
            .join(format!("{stem}.md"))
    }

    /// The note book into the ledger and onto disk.
    pub(crate) async fn sync_notes(&mut self) {
        let book = self.notes();
        if book.len() == self.ledger.notes_count()
            && self
                .ledger
                .entries()
                .iter()
                .any(|e| e.kind == govrun_context::EntryKind::Notes && e.text == book.render())
        {
            return;
        }
        self.ledger.set_notes(&book);
        let path = self.notes_path();
        let ws = self.cfg.workspace.clone();
        let text = book.to_markdown();
        let written = tokio::task::spawn_blocking(move || write_notes_file(&ws, &path, &text))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        if let Err(e) = written {
            self.observer.note(
                crate::NoteKind::Error,
                &format!("notes file write failed: {e}"),
            );
        }
    }

    /// A resumed session gets its notes back from the notes file.
    pub(crate) async fn load_notes(&mut self) {
        let path = self.notes_path();
        let ws = self.cfg.workspace.clone();
        let text = tokio::task::spawn_blocking(move || {
            inside_workspace(&ws, path.parent().unwrap_or(&ws))?;
            // The file itself must not be a link out of the workspace.
            if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "the notes file is a symlink",
                ));
            }
            std::fs::read_to_string(path)
        })
        .await
        .ok()
        .and_then(Result::ok);
        let Some(text) = text else {
            return;
        };
        let book = NoteBook::from_markdown(&text);
        if let Ok(mut b) = self.notes.lock() {
            *b = book.clone();
        }
        self.ledger.set_notes(&book);
    }
}

/// Refuses `dir` unless it resolves inside the workspace (a `.govrun` or
/// `.govrun/notes` symlink in an untrusted repository must not send notes
/// elsewhere).
fn inside_workspace(ws: &std::path::Path, dir: &std::path::Path) -> std::io::Result<()> {
    let root = ws.canonicalize()?;
    let real = dir.canonicalize()?;
    if real.starts_with(&root) {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} resolves outside the workspace", dir.display()),
        ))
    }
}

/// Writes the notes file atomically: checked to stay inside the workspace,
/// written to a fresh temp file in the same directory (mode 0600 on unix),
/// synced, then renamed over the target.
pub(crate) fn write_notes_file(
    ws: &std::path::Path,
    path: &std::path::Path,
    text: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("notes path has no directory"))?;
    // Check each existing ancestor under the workspace before creating
    // anything, so a symlinked `.govrun` never gets a directory made
    // through it.
    let mut probe = dir.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p.to_path_buf(),
            None => break,
        }
    }
    inside_workspace(ws, &probe)?;
    std::fs::create_dir_all(dir)?;
    inside_workspace(ws, dir)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".notes.{}.{nanos}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
