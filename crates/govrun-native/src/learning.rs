//! The learning record from the harness's side: one row per
//! finished task (an interactive turn group, a queue task, a goal run),
//! `/rate`, the proactive rating line and the quiet signals. It records;
//! it changes no decision. The record itself is
//! [`govrun_learn::record`].

use std::path::PathBuf;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use govrun_learn::record::{self, Row};

use crate::Harness;
use crate::observer::PaneEvent;

/// The task running now.
#[derive(Debug, Clone)]
struct Task {
    text: String,
    spend_at: u64,
    turns: u32,
    tools: u32,
    files: Vec<PathBuf>,
    /// The last `test` run: passed, and its exit code.
    test: Option<(bool, Option<i32>)>,
}

/// The last finished task, for the quiet signals.
#[derive(Debug, Clone)]
struct Last {
    ended: DateTime<Utc>,
    /// The files it edited and their modification time at the end.
    files: Vec<(PathBuf, Option<SystemTime>)>,
}

/// The harness's learning state.
#[derive(Debug, Default)]
pub struct Live {
    task: Option<Task>,
    last: Option<Last>,
    /// The last goal check: passed, and its exit code.
    goal_check: Option<(bool, Option<i32>)>,
    /// The tracked-record notice was said.
    tracked_said: bool,
}

fn mtime(p: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The record's stop word for a turn's stop.
pub(crate) fn turn_stop_word(stop: &str, idle: bool) -> &'static str {
    match stop {
        "end_turn" => "met",
        "max_tool_calls" => "max-turns",
        "stuck" => "stuck",
        "interrupted" | "stopped_by_you" if idle => "idle",
        "interrupted" | "stopped_by_you" => "user",
        "budget" => "budget",
        _ => "error",
    }
}

/// A `tests …` figure as a check: passed when nothing failed and the
/// run exited 0, with its exit code.
pub(crate) fn test_check(figure: &str) -> (bool, Option<i32>) {
    let exit = figure
        .rsplit_once(" · exit ")
        .map_or(Some(0), |(_, c)| c.trim().parse().ok());
    let failed = figure.contains(" 0 failed") || !figure.contains(" failed");
    (
        exit == Some(0) && failed && !figure.contains("not parsed"),
        exit,
    )
}

/// The record's stop word for a goal that stopped for `why`.
fn goal_stop_word(why: &str) -> &'static str {
    if why.starts_with("max-turns") {
        "max-turns"
    } else if why.starts_with("stuck") || why.starts_with("no-progress") {
        "stuck"
    } else if why.starts_with("idle") {
        "idle"
    } else if why.starts_with("stopped by you") {
        "user"
    } else if why.starts_with("max-usd") || why.contains("budget") {
        "budget"
    } else {
        "error"
    }
}

impl Harness {
    /// A line went to the agent: a task starts unless one runs (a goal's
    /// continuation, a steered turn). The rerun and re-edited signals of
    /// the last task are judged here, before the new one changes anything.
    pub(crate) fn learning_turn_starts(&mut self, text: &str) {
        if self.learning.task.is_some() {
            return;
        }
        self.learning_re_edited();
        let fp = record::fingerprint(text);
        let ws = self.workspace.clone();
        let now = Utc::now();
        if let Some(last) = record::load(&ws).last()
            && last.task_fingerprint == fp
            && now - last.at <= record::RERUN_WINDOW
        {
            let _ = record::quiet_last(&ws, record::QUIET_RERUN);
        }
        self.learning.task = Some(Task {
            text: text.to_string(),
            spend_at: self.pane.budget_spent(),
            turns: 0,
            tools: 0,
            files: Vec::new(),
            test: None,
        });
    }

    /// A call of the running task settled.
    pub(crate) fn learning_tool(
        &mut self,
        call: &govrun_agent::observer::ToolCallView,
        summary: &str,
    ) {
        let Some(t) = self.learning.task.as_mut() else {
            return;
        };
        t.tools += 1;
        if call.tool == "test"
            && let Some(figure) = govrun_govern::tests_figure(summary)
        {
            t.test = Some(test_check(&figure));
        }
        if let Some(c) = &call.change {
            let p = PathBuf::from(&c.path);
            let p = if p.is_absolute() {
                p
            } else {
                self.workspace.join(p)
            };
            if !t.files.contains(&p) {
                t.files.push(p);
            }
        }
    }

    /// A turn of the running task ended.
    pub(crate) fn learning_turn_ended(&mut self) {
        if let Some(t) = self.learning.task.as_mut() {
            t.turns += 1;
        }
    }

    /// The goal's last proof, for its row.
    pub(crate) fn learning_goal_check(&mut self, check: Option<(bool, Option<i32>)>) {
        self.learning.goal_check = check;
    }

    /// A goal ended: met, or stopped for `why`.
    pub(crate) fn learning_goal_done(&mut self, met: bool, why: &str, turns: u32, has_check: bool) {
        let check = self.learning.goal_check.take().filter(|_| has_check);
        let stop = if met { "met" } else { goal_stop_word(why) };
        let goal_text = self
            .goal
            .current
            .as_ref()
            .map(|g| g.spec.text.clone())
            .unwrap_or_default();
        if self.learning.task.is_none() {
            self.learning_turn_starts(&goal_text);
        }
        if let Some(t) = self.learning.task.as_mut() {
            t.turns = t.turns.max(turns);
            if !goal_text.is_empty() {
                t.text = goal_text;
            }
        }
        self.learning_task_done(stop, check, "goal");
    }

    /// The running task finished with `stop` (the record's word): its row
    /// goes to the record and the audit; the proactive line may show.
    pub(crate) fn learning_task_done(
        &mut self,
        stop: &str,
        check: Option<(bool, Option<i32>)>,
        source: &str,
    ) {
        let Some(t) = self.learning.task.take() else {
            return;
        };
        // A task with no `/goal --check` takes the last test run's figure.
        let check = check.or(t.test);
        let now = Utc::now();
        let spent = self.pane.budget_spent().saturating_sub(t.spend_at);
        let row = Row {
            at: now,
            task_fingerprint: record::fingerprint(&t.text),
            model: self.pane.info.model.clone(),
            attempt: 1,
            approach: record::APPROACH_PLAIN.to_string(),
            check: match check {
                Some((true, _)) => "passed",
                Some((false, _)) => "failed",
                None => "none",
            }
            .to_string(),
            exit: check.and_then(|c| c.1),
            rating: None,
            quiet: Vec::new(),
            cost_usd: spent as f64 / 1_000_000.0,
            turns: t.turns.max(1),
            stop: stop.to_string(),
            tools: t.tools,
            source: source.to_string(),
            task: None,
        };
        self.learning.last = Some(Last {
            ended: now,
            files: t.files.iter().map(|p| (p.clone(), mtime(p))).collect(),
        });
        let ws = self.workspace.clone();
        if let Err(e) = record::append(&ws, &row) {
            if e.to_string() == record::TRACKED_NOTICE {
                if !std::mem::replace(&mut self.learning.tracked_said, true) {
                    self.pane
                        .apply(PaneEvent::Notice(record::TRACKED_NOTICE.to_string()));
                }
            } else {
                self.pane.apply(PaneEvent::Info(format!(
                    "learning record: not written: {e}"
                )));
            }
            return;
        }
        if let Some(g) = self.gate_now() {
            g.record_learning(row.event());
        }
        // The proactive line: never during a queue run.
        let settings = self.learning_settings();
        let queue = source == "queue" || self.queue.running;
        let mut st = record::load_state(&ws);
        let due = st.task_done(
            settings.line && !queue,
            t.tools > 0,
            check.is_some(),
            settings.every,
            now,
        );
        let _ = record::save_state(&ws, &st);
        if due {
            self.pane
                .apply(PaneEvent::Notice(record::RATE_LINE.to_string()));
        }
    }

    /// `[learning]` from the user config (a test passes its own file); a
    /// table that does not read keeps the defaults.
    fn learning_settings(&self) -> govrun_core::config::LearningSettings {
        let text = self
            .user_config
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        govrun_core::config::user_learning_from(&text).unwrap_or_default()
    }

    /// `/rate 1|2|3`, or a key on the proactive line: the last row's
    /// rating, recorded and audited.
    pub(crate) fn learning_rate(&mut self, arg: Option<&str>) {
        let value = match record::parse_rating(arg) {
            Ok(v) => v,
            Err(e) => return self.pane.apply(PaneEvent::Info(e)),
        };
        let ws = self.workspace.clone();
        match record::rate_last(&ws, value) {
            Ok(Some(row)) => {
                if let Some(g) = self.gate_now() {
                    g.record_learning(row.rating_event(value));
                }
                self.pane
                    .apply(PaneEvent::Notice(format!("rated {value} · thanks")));
            }
            Ok(None) => self
                .pane
                .apply(PaneEvent::Notice(record::NOTHING_TO_RATE.to_string())),
            Err(e) => self
                .pane
                .apply(PaneEvent::Info(format!("rate: not recorded: {e}"))),
        }
    }

    /// The proactive line was skipped (Enter, or any other key): the next
    /// due line is passed over. Nothing is recorded in the row.
    pub(crate) fn learning_skip(&mut self) {
        let ws = self.workspace.clone();
        let mut st = record::load_state(&ws);
        st.skipped = true;
        let _ = record::save_state(&ws, &st);
    }

    /// `/undo` soon after the last task's end marks its row.
    pub(crate) fn learning_undo(&mut self) {
        let Some(last) = self.learning.last.as_mut() else {
            return;
        };
        // The undo is GovRun's own write: the re-edit check starts again
        // from the files as they are now.
        for (p, m) in last.files.iter_mut() {
            *m = mtime(p);
        }
        if Utc::now() - last.ended <= record::UNDO_WINDOW {
            let _ = record::quiet_last(&self.workspace, record::QUIET_UNDO);
        }
    }

    /// A file the last task edited changed outside GovRun within
    /// [`record::RE_EDIT_WINDOW`] of its end (the modification time is the
    /// cheap check): its row is marked `re_edited`. Judged at the next
    /// task's start and at exit.
    pub(crate) fn learning_re_edited(&mut self) {
        let Some(last) = self.learning.last.take() else {
            return;
        };
        let until = SystemTime::from(last.ended + record::RE_EDIT_WINDOW);
        let changed = last
            .files
            .iter()
            .any(|(p, before)| match (mtime(p), before) {
                (Some(now), Some(b)) => now > *b && now <= until,
                _ => false,
            });
        if changed {
            let _ = record::quiet_last(&self.workspace, record::QUIET_RE_EDITED);
        }
    }

    /// `/learn record` (and the section under `/learn`): the record's
    /// lines, offline.
    pub(crate) fn learning_lines(&self) -> Vec<String> {
        record::render(&record::load(&self.workspace))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_map_to_the_records() {
        assert_eq!(turn_stop_word("end_turn", false), "met");
        assert_eq!(turn_stop_word("interrupted", true), "idle");
        assert_eq!(turn_stop_word("stopped_by_you", false), "user");
        assert_eq!(turn_stop_word("max_tool_calls", false), "max-turns");
        assert_eq!(goal_stop_word("max-turns 20"), "max-turns");
        assert_eq!(goal_stop_word("stuck: the same failure"), "stuck");
        assert_eq!(goal_stop_word("max-usd $1.00"), "budget");
    }
}
