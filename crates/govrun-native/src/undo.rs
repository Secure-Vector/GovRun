//! `/undo`, `/checkpoints` and `/add-dir` in the pane: user actions on
//! the first screen only (an attached screen is refused by
//! [`crate::screens::FIRST_SCREEN_ONLY`]); the agent has no tool that
//! reaches them. Each is recorded in the audit.

use std::path::{Path, PathBuf};

use govrun_agent::AskView;
use govrun_tools::checkpoint::{CHECKPOINT_CAP, Checkpoint, HELD_ELSEWHERE};

use crate::Harness;
use crate::observer::PaneEvent;

/// The ask id of `/undo`'s question when the file changed since.
pub const UNDO_ASK: &str = "undo-changed";

/// The ask id of `/add-dir`'s confirmation.
pub const ADD_DIR_ASK: &str = "add-dir";

/// `n` bytes as `812 B`, `4.2 KB` or `1.3 MB`.
pub fn size_text(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// The note for index lines skipped as malformed, when there are any.
pub fn skipped_line(n: usize) -> Option<String> {
    (n > 0).then(|| {
        format!(
            "checkpoints: {n} index line{} skipped (malformed) · those changes cannot be undone",
            if n == 1 { "" } else { "s" }
        )
    })
}

/// The lines `/checkpoints` shows, newest first, numbered as `/undo <n>`
/// counts them.
pub fn checkpoint_lines(list: &[Checkpoint], used: u64) -> Vec<String> {
    if list.is_empty() {
        return vec![
            "no checkpoints yet · the agent's edits and writes are kept here for /undo".to_string(),
        ];
    }
    let mut out = vec![format!(
        "checkpoints · this session · {} of {} kept",
        size_text(used),
        size_text(CHECKPOINT_CAP)
    )];
    // The agent's changes count as `/undo <n>` does (newest is 1); an
    // undo's own checkpoint is `u<j>`, numbered oldest first. A group (one
    // `patch`) is one entry.
    let key = |c: &Checkpoint| c.group.map_or((false, c.n), |g| (true, g));
    let mut undos: Vec<(bool, u32)> = Vec::new();
    for c in list.iter().filter(|c| c.undo_of.is_some()) {
        if !undos.contains(&key(c)) {
            undos.push(key(c));
        }
    }
    let mut seen: Vec<(bool, u32)> = Vec::new();
    let mut k = 0;
    for c in list.iter().rev() {
        if seen.contains(&key(c)) {
            continue;
        }
        seen.push(key(c));
        let members: Vec<&Checkpoint> = match c.group {
            Some(g) => list
                .iter()
                .filter(|m| m.group == Some(g) && m.undo_of.is_some() == c.undo_of.is_some())
                .collect(),
            None => vec![c],
        };
        let time = chrono::DateTime::from_timestamp(c.at as i64, 0)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        let size = if members.len() > 1 {
            size_text(members.iter().map(|m| m.size).sum())
        } else if c.existed {
            size_text(c.size)
        } else {
            "new file".to_string()
        };
        let label = match undos.iter().position(|n| *n == key(c)) {
            Some(j) => format!("u{}", j + 1),
            None => {
                k += 1;
                k.to_string()
            }
        };
        let first = members.iter().map(|m| m.n).min().unwrap_or(c.n);
        let mut l = if members.len() > 1 {
            format!(
                "{label} · {time} · patch · {} files · {size} · checkpoints {first} to {}",
                members.len(),
                members.iter().map(|m| m.n).max().unwrap_or(c.n)
            )
        } else {
            format!(
                "{label} · {time} · {} · {size} · checkpoint {}",
                govrun_tui::sanitize(&c.shown),
                c.n
            )
        };
        let undone = members.iter().all(|m| m.undone);
        if let Some(m) = members.iter().find_map(|m| m.undo_of) {
            l.push_str(&format!(" · undo of #{m}"));
            if !undone {
                l.push_str(&format!(" · /undo {label} takes it back"));
            }
        }
        if members.len() > 1 {
            let names: Vec<String> = members
                .iter()
                .rev()
                .map(|m| govrun_tui::sanitize(&m.shown))
                .collect();
            l.push_str(&format!(" · {}", names.join(", ")));
        }
        if undone {
            l.push_str(" · undone");
        }
        out.push(l);
    }
    out.push("/undo takes back the newest · /undo <n> the n-th".to_string());
    out
}

/// The folder `/add-dir <raw>` adds, canonical, or why it is refused:
/// not a folder, the workspace or inside it, or a folder the read grants
/// never offer (keys, browser profiles, `/`, the home folder, GovRun's own).
pub fn add_dir_target(
    raw: &str,
    workspace: &Path,
    home: Option<&Path>,
    protected: &[PathBuf],
) -> Result<PathBuf, String> {
    let raw = raw.trim().trim_matches(['"', '\'']);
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
    if real.starts_with(&ws) {
        return Err(format!(
            "{} is in the workspace already · the agent can change it",
            real.display()
        ));
    }
    govrun_agent::outside::offer(&real, home, protected).map_err(|why| format!("not added: {why}"))
}

impl Harness {
    fn say(&mut self, s: String) {
        self.pane.apply(PaneEvent::Info(s));
    }

    fn fence_now(&self) -> Option<govrun_tools::Fence> {
        self.extensions.lock().ok().and_then(|e| e.fence.clone())
    }

    /// `/checkpoints`: the session's file changes.
    pub(crate) fn checkpoints(&mut self) {
        let lines = match self.fence_now().and_then(|f| f.checkpoints()) {
            Some(store) if store.held_elsewhere() => vec![HELD_ELSEWHERE.to_string()],
            Some(store) => {
                let mut l = checkpoint_lines(&store.list(), store.used());
                if store.evicted() > 0 {
                    l.push(govrun_tools::checkpoint::evict_note(store.cap()));
                }
                l.extend(skipped_line(store.skipped()));
                l
            }
            None => checkpoint_lines(&[], 0),
        };
        for l in lines {
            self.say(l);
        }
    }

    /// `/undo` or `/undo <k>`: puts the change back, or asks first when
    /// the file changed since the agent wrote it.
    pub(crate) fn undo(&mut self, k: crate::slash::UndoArg) {
        if self.pane.running {
            self.say("a turn is running · /undo after it".to_string());
            return;
        }
        // A fact the agent saved (`remember`) after its newest file change
        // is the newest thing to take back: it is retracted.
        if matches!(k, crate::slash::UndoArg::Newest)
            && let Some(fact) = self.memory.remember.newest()
        {
            let newer_change = self
                .fence_now()
                .and_then(|f| f.checkpoints())
                .and_then(|s| s.pick(None).ok())
                .is_some_and(|c| c.n > fact.after_checkpoint);
            if !newer_change {
                self.undo_fact(fact.id);
                return;
            }
        }
        let Some(fence) = self.fence_now() else {
            self.say("no file changes to undo in this session".to_string());
            return;
        };
        let Some(store) = fence.checkpoints() else {
            self.say("no file changes to undo in this session".to_string());
            return;
        };
        if !store.claim() {
            self.say(HELD_ELSEWHERE.to_string());
            return;
        }
        if let Some(l) = skipped_line(store.skipped()) {
            self.say(l);
        }
        let picked = match k {
            crate::slash::UndoArg::Newest => store.pick(None),
            crate::slash::UndoArg::Nth(n) => store.pick(Some(n)),
            crate::slash::UndoArg::Undo(j) => store.pick_undo(j),
        };
        let c = match picked {
            Ok(c) => c,
            Err(why) => {
                self.say(format!("undo: {why}"));
                return;
            }
        };
        // Checked before the file is read: a forged index line never
        // reaches a file outside the folders the agent may change. A
        // patch's files are checked together: one refused, none restored.
        let members = store.members(&c);
        for m in &members {
            if let Err(why) = store.verify(m, &fence) {
                self.say(format!("undo: {}", govrun_tui::sanitize(&why)));
                return;
            }
        }
        // A file in the group more than once (a `/rewind` over two edits
        // of it) holds what its newest member left; the older ones are
        // put back after it, so only the newest is checked.
        let mut seen = std::collections::HashSet::new();
        let changed: Vec<&Checkpoint> = members
            .iter()
            .filter(|m| seen.insert(m.path.clone()))
            .filter(|m| store.changed_since(m))
            .collect();
        if !changed.is_empty() {
            let shown = govrun_tui::sanitize(&c.shown);
            let (summary, reason) = if members.len() > 1 {
                let names: Vec<String> = changed
                    .iter()
                    .map(|m| govrun_tui::sanitize(&m.shown))
                    .collect();
                (
                    format!(
                        "undo patch · {} files · {} changed since the agent wrote {} · put the patch back?",
                        members.len(),
                        names.join(", "),
                        if changed.len() == 1 { "it" } else { "them" }
                    ),
                    "y overwrites them, n leaves every file as it is".to_string(),
                )
            } else {
                (
                    format!(
                        "undo · {shown} changed since the agent wrote it · put checkpoint {} back?",
                        c.n
                    ),
                    format!("{} · y overwrites it, n leaves it", c.path.display()),
                )
            };
            self.pane.apply(PaneEvent::Ask(AskView {
                ask_id: UNDO_ASK.to_string(),
                subject: String::new(),
                tool: "undo".to_string(),
                summary,
                reason: Some(reason),
                decision: None,
            }));
            // The pre-images stay until the question is answered.
            for m in &members {
                store.pin(m.n);
            }
            self.undo_pending = Some(c);
            return;
        }
        self.undo_now(&c);
    }

    /// `/undo` on a fact the agent saved: retracted off the UI thread (the
    /// journal lock can wait) and recorded in the audit as an undo of the
    /// journal entry.
    fn undo_fact(&mut self, id: String) {
        let tx = self.events_tx.clone();
        let remember = self.memory.remember.clone();
        let gate = self.gate_now();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            let line = match remember.undo(&id) {
                Ok(line) => {
                    if let Some(g) = gate {
                        let entry = format!("{}#{id}", govrun_agent::remember_tool::JOURNAL_PATH);
                        g.record_undo(Path::new(&entry), 0);
                    }
                    line
                }
                Err(e) => format!("undo: {e}"),
            };
            let _ = tx.send(PaneEvent::Info(line));
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    fn undo_now(&mut self, c: &Checkpoint) {
        let Some(fence) = self.fence_now() else {
            self.say("no file changes to undo in this session".to_string());
            return;
        };
        let Some(store) = fence.checkpoints() else {
            self.say("no file changes to undo in this session".to_string());
            return;
        };
        let members = store.members(c);
        if members.len() > 1 {
            // A patch: every file back in one step, newest first.
            let mut group = None;
            let mut done = Vec::new();
            let mut failed = Vec::new();
            for m in &members {
                match store.restore_in(m, &fence, &mut group) {
                    Ok(()) => {
                        if let Some(gate) = self.gate_now() {
                            gate.record_undo(&m.path, m.n);
                        }
                        done.push(m);
                    }
                    Err(why) => failed.push(govrun_tui::sanitize(&why)),
                }
            }
            if !done.is_empty() {
                self.learning_undo();
            }
            let first = members.iter().map(|m| m.n).min().unwrap_or(c.n);
            let last = members.iter().map(|m| m.n).max().unwrap_or(c.n);
            if failed.is_empty() {
                self.say(format!(
                    "undo patch · {} files · from checkpoints {first} to {last}",
                    done.len()
                ));
            } else {
                self.say(format!(
                    "undo patch · {} of {} files put back · {}",
                    done.len(),
                    members.len(),
                    failed.join(" · ")
                ));
            }
            return;
        }
        match store.restore(c, &fence) {
            Ok(()) => {
                if let Some(gate) = self.gate_now() {
                    gate.record_undo(&c.path, c.n);
                }
                self.learning_undo();
                let shown = govrun_tui::sanitize(&c.shown);
                self.say(format!("undone · {shown} · from checkpoint {}", c.n));
            }
            Err(why) => self.say(format!("undo: {}", govrun_tui::sanitize(&why))),
        }
    }

    /// Answers `/undo`'s question; false when `ask_id` is not it.
    pub(crate) fn undo_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        if ask_id != UNDO_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let Some(c) = self.undo_pending.take() else {
            return true;
        };
        if let Some(store) = self.fence_now().and_then(|f| f.checkpoints()) {
            for m in store.members(&c) {
                store.unpin(m.n);
            }
            store.unpin(c.n);
        }
        if allow {
            self.undo_now(&c);
        } else {
            let shown = govrun_tui::sanitize(&c.shown);
            self.say(format!("undo: cancelled · {shown} left as it is"));
        }
        true
    }

    /// `/add-dir <path>`: shows the canonical folder and asks.
    pub(crate) fn add_dir_ask(&mut self, raw: &str) {
        if self.pane.running {
            self.say("a turn is running · /add-dir after it".to_string());
            return;
        }
        if raw.trim().is_empty() {
            self.say("add-dir takes a folder: /add-dir <path>".to_string());
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let homes = self
            .gate_now()
            .map(|g| g.floor_homes().to_vec())
            .unwrap_or_default();
        let protected = govrun_agent::outside::protected_folders(&homes);
        let folder = match add_dir_target(raw, &self.workspace, home.as_deref(), &protected) {
            Ok(f) => f,
            Err(why) => {
                self.say(format!("add-dir: {}", govrun_tui::sanitize(&why)));
                return;
            }
        };
        self.pane.apply(PaneEvent::Ask(AskView {
            ask_id: ADD_DIR_ASK.to_string(),
            subject: String::new(),
            tool: "add-dir".to_string(),
            summary: format!(
                "add-dir · {}",
                govrun_tui::sanitize(&folder.display().to_string())
            ),
            reason: Some("read and write for this session · y confirms".to_string()),
            decision: None,
        }));
        self.add_dir_pending = Some(folder);
    }

    /// Answers `/add-dir`'s question; false when `ask_id` is not it.
    pub(crate) fn add_dir_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        if ask_id != ADD_DIR_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let Some(folder) = self.add_dir_pending.take() else {
            return true;
        };
        let shown = govrun_tui::sanitize(&folder.display().to_string());
        if !allow {
            self.say(format!("add-dir: cancelled · {shown} not added"));
            return true;
        }
        let Some(fence) = self.fence_now() else {
            self.say("add-dir: no session yet · try again".to_string());
            return true;
        };
        fence.add_write_root(folder.clone());
        if let Some(gate) = self.gate_now() {
            gate.add_dir_granted(&folder);
        }
        self.say(format!(
            "added · {shown} · read+write for this session · recorded in the audit · /roots forget drops it"
        ));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_plainly() {
        assert_eq!(size_text(812), "812 B");
        assert_eq!(size_text(4300), "4.2 KB");
        assert_eq!(size_text(64 * 1024 * 1024), "64.0 MB");
    }

    #[test]
    fn an_empty_list_says_so() {
        assert_eq!(
            checkpoint_lines(&[], 0),
            vec!["no checkpoints yet · the agent's edits and writes are kept here for /undo"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_dir_refuses_the_root_home_keys_and_the_workspace() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().canonicalize().unwrap();
        let ws = h.join("repo");
        let other = h.join("other");
        let ssh = h.join(".ssh");
        for d in [&ws, &other, &ssh] {
            std::fs::create_dir_all(d).unwrap();
        }
        let t = |raw: &str| add_dir_target(raw, &ws, Some(&h), &[]);
        assert!(t("/").unwrap_err().contains("filesystem root"));
        assert!(t("~").unwrap_err().contains("home folder"));
        assert!(t("~/.ssh").unwrap_err().contains(".ssh"));
        assert!(t(".").unwrap_err().contains("in the workspace already"));
        assert!(t("../nope").unwrap_err().contains("does not exist"));
        assert_eq!(t("../other").unwrap(), other);
        assert_eq!(t("~/other").unwrap(), other);
        // A link is judged where it points.
        std::os::unix::fs::symlink(&ssh, h.join("keys")).unwrap();
        assert!(t("~/keys").unwrap_err().contains(".ssh"));
    }
}
