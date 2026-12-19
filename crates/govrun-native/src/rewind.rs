//! `/rewind`: back to before a turn of this run. The agent's file
//! changes since that turn began are put back through the checkpoint
//! store (so `/undo u<j>` brings them back), the transcript is cut back to
//! before the user's message of that turn, and the model forgets that turn
//! and every later one (a `Rewind` line in the session log, so a resume
//! forgets them too). Recorded in the audit. A user command on the first
//! screen only; the agent has no tool that reaches it.

use std::collections::HashSet;
use std::path::PathBuf;

use govrun_agent::Agent;
use govrun_govern::Gate;
use govrun_tools::Fence;
use govrun_tools::checkpoint::{Checkpoint, HELD_ELSEWHERE};

use crate::observer::{EventTx, PaneEvent, Rewound};
use crate::{Cmd, Harness};

/// How many turns `/rewind` alone lists.
pub const LIST_TURNS: usize = 8;

/// How much of a turn's message the list shows.
const SHOWN_CHARS: usize = 60;

/// Where one turn of this run began: the session it ran in, its number,
/// the first checkpoint it could keep, the pane item of the user's
/// message, and the start of that message for the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindMark {
    pub session: String,
    pub turn: u32,
    pub first_checkpoint: u32,
    pub item: usize,
    pub text: String,
}

/// What `/rewind <n>` hands the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindPlan {
    pub to_turn: u32,
    pub first_checkpoint: u32,
    pub item: usize,
}

/// Why `/clear` or `/rewind` cannot run now, naming the key that works:
/// `None` when nothing is running. `ask` is `Some(is_question)` while an
/// ask is open.
pub(crate) fn busy_line_for(
    running: bool,
    ask: Option<bool>,
    awaiting: u32,
) -> Option<&'static str> {
    // Ctrl-C stops a running turn (Esc ends only a limit wait); an ask
    // with no turn running is answered; other work ends on its own.
    if running {
        Some("stop the turn first (Ctrl-C)")
    } else if ask == Some(true) {
        Some("answer the question first")
    } else if ask.is_some() {
        Some("answer the ask first (y or n)")
    } else if awaiting > 0 {
        Some("still finishing the last command · try again in a moment")
    } else {
        None
    }
}

/// The row the transcript shows after a rewind.
pub fn rewound_line(r: &Rewound) -> String {
    let mut parts = vec![format!("rewound to before turn {}", r.to_turn)];
    if r.restored > 0 {
        parts.push(format!(
            "{} file{} restored",
            r.restored,
            if r.restored == 1 { "" } else { "s" }
        ));
    } else if r.failed.is_empty() {
        parts.push("no file changes".to_string());
    }
    if r.edited > 0 {
        parts.push(format!("{} had your own later edits", r.edited));
    }
    if !r.failed.is_empty() {
        parts.push(format!(
            "{} not restored: {}",
            r.failed.len(),
            r.failed.join(", ")
        ));
    }
    parts.push(if r.last_turn > r.to_turn {
        format!("the model forgets turns {} to {}", r.to_turn, r.last_turn)
    } else {
        format!("the model forgets turn {}", r.to_turn)
    });
    if let Some(j) = r.undo {
        parts.push(format!("/undo u{j} brings the files back"));
    }
    parts.join(" · ")
}

/// The first characters of `text` on one line.
fn shown(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    govrun_tui::sanitize(&flat.chars().take(SHOWN_CHARS).collect::<String>())
}

impl Harness {
    /// A turn begins: where it began, for `/rewind`.
    pub(crate) fn mark_turn(&mut self, text: &str) {
        let Some(item) = self.pane.items.len().checked_sub(1) else {
            return;
        };
        let turn = self
            .pane
            .timeline
            .last()
            .map_or(self.pane.turn, |t| t.number);
        let first_checkpoint = self
            .extensions
            .lock()
            .ok()
            .and_then(|e| e.fence.clone())
            .and_then(|f| f.checkpoints())
            .map_or(1, |s| s.next_number());
        self.turn_marks.retain(|m| m.turn < turn);
        self.turn_marks.push(RewindMark {
            session: self.pane.info.session.clone(),
            turn,
            first_checkpoint,
            item,
            text: shown(text),
        });
    }

    /// `/rewind` lists this run's recent turns; `/rewind <n>` goes back to
    /// before turn n. Refused as `/clear` is (unattended, a launcher's
    /// child, a turn running or an answer open), and for a turn this run
    /// did not start or one that has not happened.
    pub(crate) fn rewind_cmd(&mut self, n: Option<u32>) {
        let say = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        let session = self.pane.info.session.clone();
        let marks: Vec<RewindMark> = self
            .turn_marks
            .iter()
            .filter(|m| m.session == session)
            .cloned()
            .collect();
        let Some(n) = n else {
            if marks.is_empty() {
                say(self, "rewind: no turns in this run yet".to_string());
                return;
            }
            say(
                self,
                "turns of this run · /rewind <turn> goes back to before it".to_string(),
            );
            let skip = marks.len().saturating_sub(LIST_TURNS);
            for m in &marks[skip..] {
                say(self, format!("{}  {}", m.turn, m.text));
            }
            return;
        };
        let refuse = if self.unattended {
            Some("rewind: nobody to rewind for".to_string())
        } else if !self.standalone && !self.adopted {
            Some("rewind: this session is a launcher's child · children end instead".to_string())
        } else {
            busy_line_for(self.pane.running, self.pane.ask_kind(), self.awaiting)
                .map(str::to_string)
        };
        if let Some(why) = refuse {
            say(self, why);
            return;
        }
        let last = marks.last().map_or(self.pane.turn, |m| m.turn);
        if n > last {
            say(self, format!("rewind: turn {n} is now · nothing to rewind"));
            return;
        }
        let Some(mark) = marks.iter().find(|m| m.turn == n) else {
            let reach = match marks.first() {
                Some(m) => format!(
                    " · /rewind reaches back to turn {}, the first of this run",
                    m.turn
                ),
                None => String::new(),
            };
            say(self, format!("rewind: turn {n} is not in this run{reach}"));
            return;
        };
        let plan = RewindPlan {
            to_turn: n,
            first_checkpoint: mark.first_checkpoint,
            item: mark.item,
        };
        if self.cmds.send(Cmd::Rewind(plan)).is_ok() {
            // The loop answers with the rewind and the new totals.
            self.awaiting += 1;
        }
    }
}

/// The loop's half of `/rewind <n>`: refused when a fold already took the
/// turn, else the files back, the audit rows, and the model's memory cut.
pub(crate) async fn run(agent: &mut Agent, plan: RewindPlan, tx: &EventTx) {
    let to_turn = plan.to_turn;
    let last = agent.ledger().current_turn();
    let reach = agent.rewind_reach();
    if to_turn > last {
        let _ = tx.send(PaneEvent::Info(format!(
            "rewind: turn {to_turn} is now · nothing to rewind"
        )));
        return;
    }
    if to_turn < reach {
        let line = if reach > last {
            format!("rewind: turn {to_turn} was compacted · nothing left to rewind")
        } else {
            format!("rewind: turn {to_turn} was compacted · /rewind reaches back to turn {reach}")
        };
        let _ = tx.send(PaneEvent::Info(line));
        return;
    }
    let fence = agent.toolbox().fence().clone();
    let gate = agent.gate_handle();
    let first = plan.first_checkpoint;
    let files = tokio::task::spawn_blocking(move || {
        let f = restore_files(&fence, &gate, first);
        gate.record_rewind(to_turn, f.restored);
        f
    })
    .await
    .unwrap_or_default();
    // Checked above: the fold has not taken the turn.
    let _ = agent.rewind_to(to_turn).await;
    let _ = tx.send(PaneEvent::Rewound(Box::new(Rewound {
        to_turn,
        last_turn: last,
        item: plan.item,
        ..files
    })));
}

/// Puts back every change the agent kept from checkpoint `first` on,
/// newest first, through the store's restore (each keeps the current
/// bytes first, all in one group). A file the user changed since is
/// restored too: the rewind is explicit; it is counted in `edited`.
fn restore_files(fence: &Fence, gate: &Gate, first: u32) -> Rewound {
    let mut out = Rewound::default();
    let Some(store) = fence.checkpoints() else {
        return out;
    };
    let mut list: Vec<Checkpoint> = store
        .list()
        .into_iter()
        .filter(|c| c.n >= first && !c.undone && c.undo_of.is_none())
        .collect();
    if list.is_empty() {
        return out;
    }
    if !store.claim() {
        out.failed.push(HELD_ELSEWHERE.to_string());
        return out;
    }
    list.sort_by_key(|c| std::cmp::Reverse(c.n));
    let mut group = None;
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut edited: HashSet<PathBuf> = HashSet::new();
    let mut restored: HashSet<PathBuf> = HashSet::new();
    for c in &list {
        // The newest change of a file is the one the user may have edited
        // over.
        if seen.insert(c.path.clone()) && store.changed_since(c) {
            edited.insert(c.path.clone());
        }
        match store.restore_in_rewind(c, fence, &mut group) {
            Ok(()) => {
                gate.record_undo(&c.path, c.n);
                restored.insert(c.path.clone());
            }
            Err(why) => out.failed.push(govrun_tui::sanitize(&why)),
        }
    }
    out.restored = restored.len() as u32;
    out.edited = edited.intersection(&restored).count() as u32;
    if out.restored > 0 {
        out.undo = Some(undo_count(&store.list()));
    }
    out
}

/// The number of undos `/undo u<j>` counts (a group is one): the newest is
/// the last.
fn undo_count(list: &[Checkpoint]) -> usize {
    let mut keys: Vec<(bool, u32)> = Vec::new();
    for c in list.iter().filter(|c| c.undo_of.is_some()) {
        let k = c.group.map_or((false, c.n), |g| (true, g));
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_what_went_back() {
        let r = Rewound {
            to_turn: 12,
            last_turn: 15,
            item: 0,
            restored: 3,
            edited: 1,
            failed: vec![],
            undo: Some(2),
        };
        assert_eq!(
            rewound_line(&r),
            "rewound to before turn 12 · 3 files restored · 1 had your own later edits · the model forgets turns 12 to 15 · /undo u2 brings the files back"
        );
        let none = Rewound {
            to_turn: 4,
            last_turn: 4,
            ..Default::default()
        };
        assert_eq!(
            rewound_line(&none),
            "rewound to before turn 4 · no file changes · the model forgets turn 4"
        );
    }
}

#[cfg(test)]
mod busy_tests {
    use super::busy_line_for;

    #[test]
    fn the_busy_line_names_the_key_that_works_there() {
        // A running turn stops with Ctrl-C (Esc only ends a limit wait).
        assert_eq!(
            busy_line_for(true, None, 0),
            Some("stop the turn first (Ctrl-C)")
        );
        assert_eq!(
            busy_line_for(true, Some(false), 1),
            Some("stop the turn first (Ctrl-C)")
        );
        // An ask with no turn running is answered, not stopped.
        assert_eq!(
            busy_line_for(false, Some(false), 0),
            Some("answer the ask first (y or n)")
        );
        // Work beside the turn ends on its own.
        assert_eq!(
            busy_line_for(false, None, 2),
            Some("still finishing the last command · try again in a moment")
        );
        assert_eq!(busy_line_for(false, None, 0), None);
        // A question is answered in words.
        assert_eq!(
            busy_line_for(false, Some(true), 0),
            Some("answer the question first")
        );
        assert_eq!(
            busy_line_for(false, Some(false), 0),
            Some("answer the ask first (y or n)")
        );
    }
}
