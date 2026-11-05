//! A finished native-harness task's conversation, read back from its
//! session log (`<cwd>/.govrun/sessions/<task id>.jsonl`, the stem equals
//! the audit's task id) for the launcher's `Done` tile: user lines,
//! answers, one row per tool call with its verdict, notes. Read-only,
//! tolerant (a line that does not parse is skipped), every string
//! redacted and sanitised before it is drawn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::Value;

/// The most lines a tile keeps.
pub const HISTORY_MAX: usize = 2_000;
/// The first line when older ones were left out.
pub const EARLIER: &str = "… earlier lines in the session log";
/// The tile's bottom row under a history.
pub const FINISHED_ROW: &str = "finished · r resume here · t resume in a new terminal";
/// The dim line when there is no history to show.
pub const NO_HISTORY: &str = "no message history recorded for this engine";

/// One row of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    User(String),
    Assistant(String),
    Tool(String),
    Note(String),
}

/// The session log of task `id` in `cwd`.
pub fn log_path(cwd: &Path, id: uuid::Uuid) -> PathBuf {
    cwd.join(".govrun")
        .join("sessions")
        .join(format!("{id}.jsonl"))
}

/// Redacted and sanitised, line breaks kept (sanitising the whole text
/// would turn each break into a replacement mark and fold an answer onto
/// one row).
fn clean(s: &str) -> String {
    govrun_core::secrets::redact(s)
        .0
        .split('\n')
        .map(govrun_tui::sanitize)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rows of a session log's text, the last [`HISTORY_MAX`] of them
/// (with [`EARLIER`] first when some were left out).
pub fn rows_from(text: &str) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
        match s("t") {
            "user" => {
                for l in clean(s("text")).lines() {
                    out.push(Row::User(l.to_string()));
                }
            }
            "assistant" => {
                for b in v
                    .get("blocks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(t) = b.get("Text").and_then(Value::as_str) {
                        for l in clean(t).lines() {
                            out.push(Row::Assistant(l.to_string()));
                        }
                    }
                }
            }
            "tool" => {
                let what = v
                    .get("input_summary")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| s("summary"));
                let one = what.lines().next().unwrap_or("");
                out.push(Row::Tool(format!(
                    "{} · {} · {}",
                    clean(s("tool")),
                    clean(one),
                    clean(s("verdict"))
                )));
            }
            "note" => out.push(Row::Note(
                clean(s("text")).lines().next().unwrap_or("").to_string(),
            )),
            _ => {}
        }
    }
    if out.len() > HISTORY_MAX {
        let cut = out.len() - HISTORY_MAX;
        out.drain(..cut);
        out.insert(0, Row::Note(EARLIER.to_string()));
    }
    out
}

/// The most of a session log read for a tile: its end.
pub const READ_MAX: u64 = 4 * 1024 * 1024;

/// The last [`READ_MAX`] bytes of the log, from its first whole line.
fn read_tail(path: &Path, len: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let from = len.saturating_sub(READ_MAX);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::new();
    f.take(READ_MAX).read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(if from > 0 {
        text.split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default()
    } else {
        text
    })
}

type Cache = HashMap<PathBuf, (Option<SystemTime>, u64, Arc<Vec<Row>>)>;

fn cache() -> &'static Mutex<Cache> {
    static C: std::sync::OnceLock<Mutex<Cache>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The history of task `id` in `cwd`, read once per change of its log;
/// `None` when there is no log.
pub fn history(cwd: &Path, id: uuid::Uuid) -> Option<Arc<Vec<Row>>> {
    let path = log_path(cwd, id);
    // A regular file only: never a link or a device.
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let stamp = (meta.modified().ok(), meta.len());
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((m, l, rows)) = c.get(&path)
        && (*m, *l) == stamp
    {
        return Some(rows.clone());
    }
    let text = read_tail(&path, meta.len()).ok()?;
    let rows = Arc::new(rows_from(&text));
    c.insert(path, (stamp.0, stamp.1, rows.clone()));
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r#"{"t":"start","model":"m","window":1,"cwd":"/w","ts":"x"}
{"t":"user","turn":1,"text":"fix the build"}
not json at all
{"t":"assistant","turn":1,"blocks":[{"Text":"Done, key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},{"ToolUse":{"id":"1","name":"bash","input":{}}}]}
{"t":"tool","turn":1,"call_id":"1","tool":"bash","summary":"exit 0","input_summary":"bash · cargo build","verdict":"allowed","bytes":3}
{"t":"note","turn":1,"text":"compacted"}
"#;

    #[test]
    fn a_log_reads_as_user_answer_tool_and_note_rows_redacted() {
        let rows = rows_from(LOG);
        assert_eq!(rows[0], Row::User("fix the build".into()));
        match &rows[1] {
            Row::Assistant(t) => {
                assert!(t.starts_with("Done, key"));
                assert!(!t.contains("AAAAAAAAAAAAAAAAAAAA"), "{t}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            rows[2],
            Row::Tool("bash · bash · cargo build · allowed".into())
        );
        assert_eq!(rows[3], Row::Note("compacted".into()));
    }

    #[test]
    fn a_missing_log_is_none_and_a_long_one_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        assert!(history(dir.path(), uuid::Uuid::new_v4()).is_none());
        let id = uuid::Uuid::new_v4();
        let p = log_path(dir.path(), id);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let many: String = (0..HISTORY_MAX + 5)
            .map(|i| format!("{{\"t\":\"note\",\"turn\":1,\"text\":\"n{i}\"}}\n"))
            .collect();
        std::fs::write(&p, many).unwrap();
        let rows = history(dir.path(), id).unwrap();
        assert_eq!(rows.len(), HISTORY_MAX + 1);
        assert_eq!(rows[0], Row::Note(EARLIER.into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_log_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let p = log_path(dir.path(), id);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let real = dir.path().join("elsewhere.jsonl");
        std::fs::write(&real, "{\"t\":\"note\",\"turn\":1,\"text\":\"x\"}\n").unwrap();
        std::os::unix::fs::symlink(&real, &p).unwrap();
        assert!(history(dir.path(), id).is_none());
    }
}
