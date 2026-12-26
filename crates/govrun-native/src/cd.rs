//! `/cd <path>`: the user moves the session to another folder. The
//! workspace fence is the security boundary, so only the user's typed
//! command moves it, answered on the first screen: the agent has no tool
//! that reaches it, the repository's policy cannot allow it, and an
//! attached screen is refused ([`crate::screens::refused_slash`]).
//!
//! The move ends this session (receipt, audit, a note in its log) and
//! starts a new one in the folder, in the same pane: that folder's policy,
//! brief, memory, checkpoints and proposals load as at a start; the
//! session's read and site grants and the repository confirmations stay
//! with the old folder.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use govrun_agent::AskView;

use crate::Harness;
use crate::observer::PaneEvent;

/// The ask id of `/cd`'s confirmation: a shape no provider's tool-call id
/// has, so a gate ask is never taken for it.
pub const CD_ASK: &str = "govrun:cd";

/// Said while the `/cd` question is open and something else is typed: the
/// question is modal, nothing runs until it is answered.
pub const ANSWER_FIRST: &str = "answer the /cd question first · y moves, n stays";

/// What the new session hands the harness besides the pane event: the
/// views it reads the session's memory through, and its team.
pub struct CdViews {
    pub facts: crate::wiring::FactsView,
    pub memory: crate::wiring::MemoryView,
    pub team: Option<govrun_team::Team>,
}

/// Where the loop leaves [`CdViews`] for the harness.
pub type CdSlot = Arc<Mutex<Option<CdViews>>>;

/// The `/cd` line a typed `cd` line means, or `None` when it goes to the
/// model as typed. `cd` alone is `/cd`; `cd <path>` is `/cd <path>` when
/// the path is one argument (quoted with `'` or `"` when it has spaces,
/// `~` allowed) and names an existing folder, absolute or under `root`.
/// Anything else (`cd into src and run tests`, `cd a && ls`, a folder
/// that does not exist) is a message for the model.
pub fn bare_cd(text: &str, root: Option<&Path>, home: Option<&Path>) -> Option<String> {
    let text = text.trim();
    if text == "cd" {
        return Some("/cd".to_string());
    }
    let rest = text.strip_prefix("cd")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let arg = rest.trim();
    let path = match arg.chars().next()? {
        q @ ('"' | '\'') => {
            let inner = arg.strip_prefix(q)?.strip_suffix(q)?;
            if inner.is_empty() || inner.contains(q) {
                return None;
            }
            inner
        }
        _ => {
            const SHELL: &[char] = &[
                '&', ';', '|', '<', '>', '$', '`', '(', ')', '*', '?', '\'', '"',
            ];
            if arg.contains(char::is_whitespace) || arg.contains(SHELL) {
                return None;
            }
            arg
        }
    };
    let given = match path.strip_prefix("~") {
        Some("") => home?.to_path_buf(),
        Some(r) if r.starts_with('/') => home?.join(&r[1..]),
        Some(_) => return None,
        None if Path::new(path).is_absolute() => PathBuf::from(path),
        None => root?.join(path),
    };
    given.is_dir().then(|| format!("/cd {arg}"))
}

/// The folder `/cd <raw>` moves to, canonical (links resolved: the real
/// folder is the new root), or why it is refused: not an existing folder,
/// the workspace itself, or a folder never offered to the agent (the
/// filesystem root, the home folder, key and credential stores, browser
/// profiles, GovRun's own records).
pub fn cd_target(
    raw: &str,
    workspace: &Path,
    home: Option<&Path>,
    protected: &[PathBuf],
) -> Result<PathBuf, String> {
    let raw = raw.trim().trim_matches(['"', '\'']);
    if raw.is_empty() {
        return Err("cd takes a folder: /cd <path>".to_string());
    }
    let given = match raw.strip_prefix("~/") {
        Some(rest) => home
            .map(|h| h.join(rest))
            .ok_or_else(|| "no home folder to expand ~".to_string())?,
        None if raw == "~" => home
            .map(Path::to_path_buf)
            .ok_or_else(|| "no home folder to expand ~".to_string())?,
        None => {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                workspace.join(p)
            }
        }
    };
    let real = given
        .canonicalize()
        .map_err(|_| format!("{} does not exist", given.display()))?;
    if !real.is_dir() {
        return Err(format!("{} is not a folder", real.display()));
    }
    let ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    if real == ws {
        return Err(format!("{} is the workspace already", real.display()));
    }
    govrun_agent::outside::offer(&real, home, protected).map_err(|why| format!("not moved: {why}"))
}

/// Why `/cd` cannot run now; `None` when it can. A launcher's child, a
/// scripted (headless) run and an unattended run stay where they started;
/// a running turn, a running queue and running team members finish first.
pub fn cd_refusal(
    child: bool,
    scripted: bool,
    unattended: bool,
    queue_running: bool,
    turn_running: bool,
    members_live: usize,
) -> Option<&'static str> {
    if child {
        Some("cd: this session is a launcher's child · it stays in its folder")
    } else if scripted {
        Some("cd: a scripted run stays in its folder")
    } else if unattended || queue_running {
        Some("a queue run is going · /cd after it")
    } else if turn_running {
        Some("a turn is running · /cd after it")
    } else if members_live > 0 {
        Some("team members are running · stop them first: /agents")
    } else {
        None
    }
}

/// The question: `move the workspace to ~/other-project?`.
pub fn ask_summary(folder: &Path, home: Option<&Path>) -> String {
    format!(
        "move the workspace to {}?",
        govrun_tui::sanitize(&crate::place::home_short(folder, home))
    )
}

/// The question's second half.
pub const ASK_REASON: &str =
    "writes will be allowed there · this session ends and a new one starts there · y/n";

impl Harness {
    /// `/cd`: alone, the workspace and the readable folders; with a path,
    /// the question (nothing moves before `y`).
    pub(crate) fn cd_cmd(&mut self, arg: Option<String>) {
        let Some(raw) = arg else {
            self.roots(false);
            return;
        };
        let child = !self.standalone && !self.adopted;
        let busy = self.pane.running || self.pane.ask.is_some() || self.awaiting > 0;
        if let Some(why) = cd_refusal(
            child,
            self.scripted,
            self.unattended,
            self.queue.running,
            busy,
            self.members_live(),
        ) {
            self.pane.apply(PaneEvent::Info(why.to_string()));
            return;
        }
        let home = govrun_core::paths::user_home();
        let folder = match self.cd_resolve(&raw) {
            Ok(f) => f,
            Err(why) => {
                self.pane.apply(PaneEvent::Info(format!(
                    "cd: {}",
                    govrun_tui::sanitize(&why)
                )));
                return;
            }
        };
        self.pane.apply(PaneEvent::Ask(AskView {
            ask_id: CD_ASK.to_string(),
            subject: String::new(),
            tool: "cd".to_string(),
            summary: ask_summary(&folder, home.as_deref()),
            reason: Some(ASK_REASON.to_string()),
            decision: None,
        }));
        self.cd_pending = Some((raw, folder));
    }

    /// [`cd_target`] for `raw` from this session's workspace.
    fn cd_resolve(&self, raw: &str) -> Result<PathBuf, String> {
        let home = govrun_core::paths::user_home();
        let homes = self
            .gate_now()
            .map(|g| g.floor_homes().to_vec())
            .unwrap_or_default();
        let protected = govrun_agent::outside::protected_folders(&homes);
        cd_target(raw, &self.workspace, home.as_deref(), &protected)
    }

    /// True (and says so) while the `/cd` question waits: a new turn, a
    /// `!command` or another command waits for the answer.
    pub(crate) fn cd_modal(&mut self) -> bool {
        if self.cd_pending.is_none() {
            return false;
        }
        self.pane.apply(PaneEvent::Info(ANSWER_FIRST.to_string()));
        true
    }

    /// Answers `/cd`'s question; false when `ask_id` is not it (or no
    /// `/cd` question is open).
    pub(crate) fn cd_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        if ask_id != CD_ASK || self.cd_pending.is_none() {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let Some((raw, folder)) = self.cd_pending.take() else {
            return true;
        };
        if !allow {
            self.pane.apply(PaneEvent::Info(format!(
                "cd: cancelled · the session stays in {}",
                govrun_tui::sanitize(&self.workspace.display().to_string())
            )));
            return true;
        }
        // Checked again: something may have started while it was asked.
        let child = !self.standalone && !self.adopted;
        let busy = self.pane.running || self.pane.ask.is_some() || self.awaiting > 0;
        if let Some(why) = cd_refusal(
            child,
            self.scripted,
            self.unattended,
            self.queue.running,
            busy,
            self.members_live(),
        ) {
            self.pane.apply(PaneEvent::Info(why.to_string()));
            return true;
        }
        // Resolved again: the folder must be the one the user saw. A link
        // swapped in since the question (by anything) moves nothing.
        match self.cd_resolve(&raw) {
            Ok(again) if again == folder => {}
            _ => {
                self.pane.apply(PaneEvent::Info(format!(
                    "cd: {} changed since the question · nothing moved",
                    govrun_tui::sanitize(&folder.display().to_string())
                )));
                return true;
            }
        }
        self.cd_send(folder);
        true
    }

    /// Hands the move to the loop: it ends this session and starts the
    /// new one in `folder`, then answers with [`PaneEvent::Moved`].
    fn cd_send(&mut self, folder: PathBuf) {
        let events = self.audit.read_task(self.task_id).unwrap_or_default();
        let (files, flags) = crate::counts(&events);
        let plan = crate::CdPlan {
            new_task: uuid::Uuid::new_v4(),
            // The window title and the launcher's tile follow the folder.
            name: govrun_core::default_agent_name(None, &folder.display().to_string()),
            files,
            flags,
            screens: self.screens.clone(),
            workspace: folder,
            views: self.cd_views.clone(),
        };
        if self.cmds.send(crate::Cmd::Cd(plan)).is_ok() {
            // The loop answers with the hand-over and the new totals.
            self.awaiting += 1;
        }
    }

    /// The harness follows the move: the old session's receipt is written
    /// in the old folder, then everything that names the folder or reads
    /// the session's memory and team points at the new one.
    pub(crate) fn cd_moved(&mut self, m: &mut crate::observer::Moved) {
        self.remote.close_all();
        m.cleared.receipt_error = self.save_receipt_as(
            m.cleared.old_task,
            &m.cleared.old_session,
            govrun_core::FinishReason::Completed,
        );
        self.task_id = m.cleared.new_task;
        self.workspace = m.workspace.clone();
        self.name = govrun_core::default_agent_name(None, &m.workspace.display().to_string());
        self.first_task = None;
        self.rule_shown = None;
        self.undo_pending = None;
        self.add_dir_pending = None;
        self.cd_pending = None;
        self.queue = crate::queue::Queue::default();
        self.goal_forget();
        let views = self.cd_views.lock().ok().and_then(|mut v| v.take());
        if let Some(v) = views {
            self.facts = v.facts;
            self.memory = v.memory;
            self.pane.team = v.team.clone().map(crate::pane::TeamView);
            if let Some(t) = &v.team {
                t.set_idle_limit(self.idle_cfg);
            }
            self.team = v.team;
        }
        self.pane.search_keyless = self
            .extensions
            .lock()
            .map(|e| crate::extensions::search_is_bare(&e))
            .unwrap_or(false);
        self.place_at = None;
        // A socket that could not move to the new folder was closed.
        if self.screens.as_ref().is_some_and(|s| s.closed()) {
            self.screens = None;
        }
        let _ = crate::term::retitle(&mut std::io::stdout(), &self.name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_bare_cd_needs_one_argument_naming_a_folder() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("ws");
        let home = d.path().join("home");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(home.join("proj")).unwrap();
        std::fs::write(root.join("file.txt"), "x").unwrap();
        let b = |t: &str| bare_cd(t, Some(&root), Some(&home));
        assert_eq!(b("cd").as_deref(), Some("/cd"));
        assert_eq!(b("cd src").as_deref(), Some("/cd src"));
        assert_eq!(b("cd ~").as_deref(), Some("/cd ~"));
        assert_eq!(b("cd ~/proj").as_deref(), Some("/cd ~/proj"));
        let abs = root.join("src");
        let line = format!("cd {}", abs.display());
        assert_eq!(b(&line), Some(format!("/cd {}", abs.display())));
        for t in [
            "cd file.txt",
            "cd nope",
            "cd src extra",
            "cd src&&ls",
            "cd ~other",
            "cd \"src",
            "cd ''",
            "cd -",
            "cdsrc",
            "please cd src",
        ] {
            assert_eq!(b(t), None, "{t}");
        }
        // No folder to read a relative path from: only absolute ones move.
        assert_eq!(bare_cd("cd src", None, Some(&home)), None);
    }

    #[cfg(unix)]
    #[test]
    fn cd_target_takes_a_real_folder_and_refuses_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().canonicalize().unwrap();
        let ws = h.join("repo");
        let other = h.join("other");
        let ssh = h.join(".ssh");
        for d in [&ws, &other, &ssh, &ws.join("sub")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(h.join("file.txt"), "x").unwrap();
        let t = |raw: &str| cd_target(raw, &ws, Some(&h), &[]);
        assert!(t("/").unwrap_err().contains("filesystem root"));
        assert!(t("~").unwrap_err().contains("home folder"));
        assert!(t("~/.ssh").unwrap_err().contains(".ssh"));
        assert!(t(".").unwrap_err().contains("the workspace already"));
        assert!(t("../nope").unwrap_err().contains("does not exist"));
        assert!(t("~/file.txt").unwrap_err().contains("not a folder"));
        assert!(t("  ").unwrap_err().contains("/cd <path>"));
        assert_eq!(t("../other").unwrap(), other);
        assert_eq!(t("~/other").unwrap(), other);
        assert_eq!(t("sub").unwrap(), ws.join("sub"));
        // A link is followed: the real folder is the new root.
        std::os::unix::fs::symlink(&other, h.join("link")).unwrap();
        assert_eq!(t("~/link").unwrap(), other);
        std::os::unix::fs::symlink(&ssh, h.join("keys")).unwrap();
        assert!(t("~/keys").unwrap_err().contains(".ssh"));
        // GovRun's own records are never a workspace.
        let own = h.join("govrun-data");
        std::fs::create_dir_all(&own).unwrap();
        assert!(
            cd_target("~/govrun-data", &ws, Some(&h), std::slice::from_ref(&own))
                .unwrap_err()
                .contains("harness's own records")
        );
    }

    #[test]
    fn cd_refusal_names_what_waits() {
        assert!(
            cd_refusal(true, false, false, false, false, 0)
                .unwrap()
                .contains("child")
        );
        assert!(
            cd_refusal(false, false, true, false, false, 0)
                .unwrap()
                .contains("queue")
        );
        assert!(
            cd_refusal(false, false, false, true, false, 0)
                .unwrap()
                .contains("queue")
        );
        assert_eq!(
            cd_refusal(false, false, false, false, true, 0),
            Some("a turn is running · /cd after it")
        );
        assert!(
            cd_refusal(false, false, false, false, false, 2)
                .unwrap()
                .contains("/agents")
        );
        assert_eq!(
            cd_refusal(false, true, false, false, false, 0),
            Some("cd: a scripted run stays in its folder")
        );
        assert_eq!(cd_refusal(false, false, false, false, false, 0), None);
    }
}
