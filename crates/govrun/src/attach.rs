//! `govrun attach`: this terminal as one more screen of a running
//! harness. The harness keeps running when the screen detaches (Ctrl-\)
//! or its window closes.

use std::path::Path;

use chrono::{DateTime, Utc};
use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_engines::screens;
use uuid::Uuid;

/// A harness another terminal can attach to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: Uuid,
    /// The agent's name from its audit (`-` when unknown).
    pub name: String,
    started: Option<DateTime<Utc>>,
}

impl Session {
    /// The id as `govrun attach` shows and takes it.
    pub fn short(&self) -> String {
        self.id.to_string().chars().take(8).collect()
    }
}

fn session_of(id: Uuid, audit: Option<&LocalAudit>) -> Session {
    let started = audit.and_then(|a| a.read_task(id).ok()).and_then(|events| {
        events.into_iter().find_map(|e| match e.kind {
            EventKind::TaskStarted { name, .. } => Some((name, e.at)),
            _ => None,
        })
    });
    let (name, at) = match started {
        Some((name, at)) => (name, Some(at)),
        None => (None, None),
    };
    Session {
        id,
        name: name
            .map(|n| govrun_tui::sanitize(&n))
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "-".to_string()),
        started: at,
    }
}

/// The harnesses listening in `dir`, newest first (nothing is removed:
/// `govrun doctor --fix` removes stale sockets).
pub fn live_sessions(dir: &Path, audit: Option<&LocalAudit>) -> Vec<Session> {
    let mut ids = screens::scan(dir).0;
    // Pipes (Windows) are not files: the audit names the candidates.
    if let Some(a) = audit {
        for id in a.list_tasks().unwrap_or_default() {
            if !ids.contains(&id) && screens::exists(dir, id) {
                ids.push(id);
            }
        }
    }
    let mut out: Vec<Session> = ids.into_iter().map(|id| session_of(id, audit)).collect();
    out.sort_by(|a, b| b.started.cmp(&a.started).then(a.id.cmp(&b.id)));
    out
}

/// The session `target` names: its number in the list (1 first), or a
/// prefix of its id of at least four characters.
pub fn resolve<'a>(target: &str, sessions: &'a [Session]) -> Result<&'a Session, String> {
    let t = target.trim().to_ascii_lowercase();
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        let n: usize = t.parse().unwrap_or(0);
        return match n.checked_sub(1).and_then(|i| sessions.get(i)) {
            Some(s) => Ok(s),
            None => Err(format!(
                "no session {n} · govrun attach lists the {} running",
                sessions.len()
            )),
        };
    }
    if t.chars().count() < 4 || !t.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("give a session number, or 4 or more characters of its id".to_string());
    }
    let hits: Vec<&Session> = sessions
        .iter()
        .filter(|s| s.id.to_string().starts_with(&t))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no running session {t} · govrun attach lists them")),
        many => Err(format!(
            "session {t} is ambiguous: {}",
            many.iter()
                .map(|s| s.short())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The list `govrun attach` prints without a target.
pub fn list_lines(sessions: &[Session], screens_of: &dyn Fn(Uuid) -> usize) -> Vec<String> {
    if sessions.is_empty() {
        return vec!["no session to attach to · start one with govrun".to_string()];
    }
    let mut out: Vec<String> = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let n = screens_of(s.id);
            let screens = if n == 1 {
                "1 screen".to_string()
            } else {
                format!("{n} screens")
            };
            format!("{:>2}  {}  {}  {screens}", i + 1, s.short(), s.name)
        })
        .collect();
    out.push("govrun attach <number or id> attaches this terminal · Ctrl-\\ detaches".to_string());
    out
}

/// `govrun doctor`'s lines on the session sockets: the live sessions,
/// and the stale sockets (removed with `fix`). `candidates` (the audit's
/// tasks) are tried one by one where sessions are pipes, not files.
pub fn doctor_lines(dir: Option<&Path>, fix: bool, candidates: &[Uuid]) -> Vec<String> {
    let Some(dir) = dir else {
        return vec!["screens: no folder for session sockets".to_string()];
    };
    let (mut live, stale) = if fix {
        screens::sweep(dir)
    } else {
        screens::scan(dir)
    };
    for id in candidates {
        if !live.contains(id) && cfg!(windows) && screens::exists(dir, *id) {
            live.push(*id);
        }
    }
    let mut out = Vec::new();
    if live.is_empty() {
        out.push(format!("screens: no live session · {}", dir.display()));
    } else {
        let ids: Vec<String> = live
            .iter()
            .map(|id| id.to_string().chars().take(8).collect())
            .collect();
        let word = if live.len() == 1 {
            "session"
        } else {
            "sessions"
        };
        out.push(format!(
            "screens: {} live {word} ({}) · {}",
            live.len(),
            ids.join(", "),
            dir.display()
        ));
    }
    if !stale.is_empty() {
        let n = stale.len();
        let word = if n == 1 { "socket" } else { "sockets" };
        out.push(if fix {
            format!("screens: removed {n} stale {word}")
        } else {
            format!("screens: {n} stale {word} · govrun doctor --fix removes them")
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, name: &str) -> Session {
        Session {
            id: Uuid::parse_str(id).unwrap(),
            name: name.to_string(),
            started: None,
        }
    }

    fn sessions() -> Vec<Session> {
        vec![
            s("1a2b3c4d-0000-4000-8000-000000000001", "docs pass"),
            s("1a2b9999-0000-4000-8000-000000000002", "repo"),
            s("5e6f7a8b-0000-4000-8000-000000000003", "fix login"),
        ]
    }

    #[test]
    fn a_number_or_a_prefix_names_one_session() {
        let all = sessions();
        assert_eq!(resolve("3", &all).unwrap().name, "fix login");
        assert_eq!(resolve("1A2B3C", &all).unwrap().name, "docs pass");
        assert!(resolve("1a2b", &all).unwrap_err().contains("ambiguous"));
        assert!(resolve("4", &all).unwrap_err().contains("no session 4"));
        assert!(resolve("0", &all).is_err());
        assert!(resolve("abc", &all).is_err(), "too short");
        assert!(resolve("zzzz", &all).is_err(), "not hex");
        assert!(
            resolve("ffff", &all)
                .unwrap_err()
                .contains("no running session")
        );
    }

    #[test]
    fn the_list_numbers_sessions_and_says_how_to_attach() {
        let all = sessions();
        let l = list_lines(&all, &|_| 2);
        assert_eq!(l[0], " 1  1a2b3c4d  docs pass  2 screens");
        assert!(l.last().unwrap().contains("Ctrl-\\ detaches"));
        assert_eq!(
            list_lines(&[], &|_| 1),
            vec!["no session to attach to · start one with govrun"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_lists_live_sockets_and_removes_stale_ones() {
        let tmp = tempfile::Builder::new()
            .prefix("gr")
            .tempdir_in("/tmp")
            .unwrap();
        let dir = tmp.path().join("run");
        let live = Uuid::new_v4();
        let _l = screens::Listener::bind(&dir, live).unwrap();
        let gone = Uuid::new_v4();
        // A stale socket nothing streams on. Not a dropped listener: a
        // process another test spawns meanwhile could inherit that and keep
        // it listening.
        drop(std::os::unix::net::UnixDatagram::bind(screens::socket_path(&dir, gone)).unwrap());
        // Listing never removes.
        let found = live_sessions(&dir, None);
        assert_eq!(found.len(), 1);
        let l = doctor_lines(Some(&dir), false, &[]);
        assert!(l[0].starts_with("screens: 1 live session ("), "{l:?}");
        assert_eq!(
            l[1],
            "screens: 1 stale socket · govrun doctor --fix removes them"
        );
        assert!(screens::exists(&dir, gone));
        // --fix removes it.
        let l = doctor_lines(Some(&dir), true, &[]);
        assert_eq!(l[1], "screens: removed 1 stale socket");
        assert!(!screens::exists(&dir, gone));
        assert_eq!(doctor_lines(Some(&dir), false, &[]).len(), 1);
        let found = live_sessions(&dir, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, live);
        assert_eq!(found[0].name, "-");
    }
}
