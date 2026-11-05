//! Session ids and the `/resume` listing.

use std::path::{Path, PathBuf};

use govrun_agent::{SessionLine, SessionLog};

/// Where a workspace keeps its session logs.
pub fn sessions_dir(workspace: &Path) -> PathBuf {
    workspace.join(".govrun").join("sessions")
}

/// The short form of a session id: its first eight characters.
pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// How many earlier turns a resume shows again.
pub const REPLAY_TURNS: usize = 20;

/// A resumed session's last [`REPLAY_TURNS`] turns from its log, for the
/// pane: each turn's user text and the text blocks of its answer. Tool
/// rows, asks and verdicts stay in the audit. `turns` is the resumed
/// agent's count (`Agent::turns_run`), the one its Info line says.
pub fn replay(lines: &[SessionLine], turns: usize) -> crate::observer::PaneEvent {
    let mut rows: Vec<(u32, crate::observer::ReplayRow)> = Vec::new();
    for l in lines {
        match l {
            SessionLine::User { turn, text } => match rows.last_mut() {
                // A line typed into a running turn joins it.
                Some((t, r)) if t == turn => {
                    r.user.push('\n');
                    r.user.push_str(text);
                }
                _ => rows.push((
                    *turn,
                    crate::observer::ReplayRow {
                        user: text.clone(),
                        answer: String::new(),
                    },
                )),
            },
            // `/rewind`: the turns it went back over are not shown again.
            SessionLine::Rewind { to_turn, .. } => rows.retain(|(t, _)| t < to_turn),
            SessionLine::Assistant { turn, blocks } => {
                if let Some((_, r)) = rows.iter_mut().rev().find(|(t, _)| t == turn) {
                    for b in blocks {
                        if let govrun_provider::Block::Text(t) = b
                            && !t.trim().is_empty()
                        {
                            if !r.answer.is_empty() {
                                r.answer.push_str("\n\n");
                            }
                            r.answer.push_str(t.trim_end());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let skip = rows.len().saturating_sub(REPLAY_TURNS);
    let rows = rows.into_iter().skip(skip).map(|(_, r)| r).collect();
    crate::observer::PaneEvent::Replay { rows, turns }
}

/// [`replay`] of the log at `path`; `None` when it cannot be read.
pub fn replay_from(path: &Path, turns: usize) -> Option<crate::observer::PaneEvent> {
    SessionLog::read(path).ok().map(|l| replay(&l, turns))
}

/// One earlier session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub path: PathBuf,
    /// Seconds since the epoch the log was last written.
    pub modified: u64,
    pub turns: u32,
    /// The first user message, on one line.
    pub first: String,
}

impl SessionInfo {
    /// `a1b2c3d4 · 3 turns · fix the login bug`
    pub fn line(&self) -> String {
        let first: String = self.first.chars().take(60).collect();
        let turns = if self.turns == 1 { "turn" } else { "turns" };
        format!("{} · {} {turns} · {first}", short_id(&self.id), self.turns)
    }
}

/// The sessions under `workspace`, newest first.
pub fn list(workspace: &Path) -> Vec<SessionInfo> {
    let Ok(dir) = std::fs::read_dir(sessions_dir(workspace)) else {
        return Vec::new();
    };
    let mut out: Vec<SessionInfo> = dir
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                return None;
            }
            let id = path.file_stem()?.to_string_lossy().to_string();
            let modified = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let lines = SessionLog::read(&path).unwrap_or_default();
            let mut turns = 0;
            let mut first = String::new();
            for l in &lines {
                if let SessionLine::User { text, .. } = l {
                    turns += 1;
                    if first.is_empty() {
                        first = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                }
            }
            Some(SessionInfo {
                id,
                path,
                modified,
                turns,
                first,
            })
        })
        .collect();
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
    out
}

/// The session `wanted` names: a full id or a unique prefix of at least
/// four characters.
pub fn find(workspace: &Path, wanted: &str) -> Result<SessionInfo, String> {
    let wanted = wanted.trim();
    if wanted.chars().count() < 4 {
        return Err("a session id needs at least 4 characters".to_string());
    }
    let hits: Vec<SessionInfo> = list(workspace)
        .into_iter()
        .filter(|s| s.id.starts_with(wanted))
        .collect();
    match hits.len() {
        0 => Err(format!("no session {wanted} in this workspace")),
        1 => Ok(hits.into_iter().next().expect("one hit")),
        _ => Err(format!(
            "session {wanted} is ambiguous: {}",
            hits.iter()
                .map(|s| short_id(&s.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(ws: &Path, id: &str, users: &[&str]) {
        let dir = sessions_dir(ws);
        std::fs::create_dir_all(&dir).unwrap();
        let log = SessionLog::open(&dir.join(format!("{id}.jsonl"))).unwrap();
        for (i, u) in users.iter().enumerate() {
            log.append(&SessionLine::User {
                turn: i as u32 + 1,
                text: u.to_string(),
            })
            .unwrap();
        }
    }

    #[test]
    fn lists_sessions_and_finds_them_by_prefix() {
        let ws = tempfile::tempdir().unwrap();
        assert!(list(ws.path()).is_empty());
        log(
            ws.path(),
            "a1b2c3d4-0000",
            &["fix the  login bug", "and test it"],
        );
        log(ws.path(), "a1b2ffff-0000", &["docs"]);
        let all = list(ws.path());
        assert_eq!(all.len(), 2);
        let first = all.iter().find(|s| s.id.starts_with("a1b2c3")).unwrap();
        assert_eq!(first.line(), "a1b2c3d4 · 2 turns · fix the login bug");
        assert_eq!(find(ws.path(), "a1b2c3").unwrap().id, "a1b2c3d4-0000");
        assert!(find(ws.path(), "a1b2").unwrap_err().contains("ambiguous"));
        assert!(find(ws.path(), "zz99").unwrap_err().contains("no session"));
        assert!(find(ws.path(), "a1").is_err());
    }
}
