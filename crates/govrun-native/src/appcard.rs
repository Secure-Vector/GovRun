//! `/app`: the SecureVector app's state as a card.

use std::time::SystemTime;

use govrun_app::{AppState, AppStatus};

use crate::list::{ListKind, ListOverlay, ListRow};

/// `r` on the card (and `/app retry`) looks for the app now.
pub const RETRY_KEY: char = 'r';

/// The card's last line.
pub const RETRY_LINE: &str = "r retries now · /app retry does the same";

/// How long ago `at` was, in plain words: `none yet`, `12 s ago`,
/// `3 min ago`, `2 h ago`.
pub fn since(at: Option<SystemTime>, now: SystemTime) -> String {
    let Some(at) = at else {
        return "none yet".to_string();
    };
    let s = now.duration_since(at).map_or(0, |d| d.as_secs());
    match s {
        0..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// What the state means for the person, in one line.
pub fn state_note(state: AppState) -> String {
    match state {
        AppState::Connected => "connected · detection on".to_string(),
        AppState::InstalledNotRunning => {
            "installed, not running · start it to turn detection on".to_string()
        }
        AppState::NotInstalled => "not installed · detection off".to_string(),
    }
}

/// The card's rows as plain text, one `label: value` each (also what the
/// tests and the transcript read).
pub fn card_lines(status: &AppStatus, now: SystemTime) -> Vec<(String, String)> {
    let mut rows = vec![
        ("state".to_string(), state_note(status.state)),
        (
            "address".to_string(),
            if status.address.is_empty() {
                "none".to_string()
            } else {
                status.address.clone()
            },
        ),
        ("last answer".to_string(), since(status.last_health, now)),
        (
            "events sent".to_string(),
            format!("{} this session", status.forwarded),
        ),
    ];
    if status.state == AppState::NotInstalled {
        rows.push((
            "install".to_string(),
            govrun_tui::brand::APP_INSTALL_URL.to_string(),
        ));
    }
    if let Some(note) = &status.note {
        rows.push(("note".to_string(), note.clone()));
    }
    rows
}

/// The `/app` overlay.
pub fn app_list(status: &AppStatus, now: SystemTime) -> ListOverlay {
    let rows = card_lines(status, now)
        .into_iter()
        .map(|(label, note)| {
            let mut r = ListRow::item(&label, &label, &note);
            r.enabled = true;
            r
        })
        .collect();
    ListOverlay::new(ListKind::App, govrun_tui::brand::APP_CARD_TITLE, rows)
        .with_footer(&[RETRY_LINE])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn status(state: AppState) -> AppStatus {
        AppStatus {
            state,
            address: "http://127.0.0.1:8741".into(),
            last_health: None,
            forwarded: 0,
            note: None,
        }
    }

    #[test]
    fn the_card_names_the_state_address_answer_and_count() {
        let now = SystemTime::now();
        let mut s = status(AppState::Connected);
        s.last_health = Some(now - Duration::from_secs(12));
        s.forwarded = 7;
        let rows = card_lines(&s, now);
        assert_eq!(rows[0], ("state".into(), "connected · detection on".into()));
        assert_eq!(rows[1].1, "http://127.0.0.1:8741");
        assert_eq!(rows[2].1, "12 s ago");
        assert_eq!(rows[3].1, "7 this session");
        assert_eq!(rows.len(), 4, "no install row while connected");
        let rows = card_lines(&status(AppState::InstalledNotRunning), now);
        assert!(rows[0].1.starts_with("installed, not running"));
        assert_eq!(rows[2].1, "none yet");
        let rows = card_lines(&status(AppState::NotInstalled), now);
        assert_eq!(rows[0].1, "not installed · detection off");
        assert_eq!(rows[4].1, govrun_tui::brand::APP_INSTALL_URL);
        assert_eq!(
            since(Some(now - Duration::from_secs(300)), now),
            "5 min ago"
        );
        assert_eq!(since(Some(now - Duration::from_secs(7300)), now), "2 h ago");
    }

    #[test]
    fn slash_app_shows_the_state_and_retry_runs_discovery() {
        use crate::slash::{Slash, parse};
        assert_eq!(parse("/app"), Ok(Slash::App(false)));
        assert_eq!(parse("/app retry"), Ok(Slash::App(true)));
        assert!(parse("/app nope").is_err());
        // The card is a list whose `r` key reaches the caller.
        let l = app_list(&status(AppState::NotInstalled), SystemTime::now());
        assert_eq!(l.kind, ListKind::App);
        assert_eq!(l.footer, vec![RETRY_LINE.to_string()]);
        assert!(l.rows.iter().all(|r| r.enabled));
    }
}
