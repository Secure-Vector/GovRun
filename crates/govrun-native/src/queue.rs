//! The session's task queue: tasks added with `/queue <task>` (or read
//! from a file by `govrun run --queue`) run one after the other, each as
//! its own turn in the session, under the same gate, asks and budget as
//! a typed message.

/// Columns of a task's text in the `/queue` list and the receipt.
pub const TEXT_COLS: usize = 48;
/// The usage line `/queue` answers a bad argument with.
pub const USAGE: &str =
    "/queue <task>, /queue, /queue drop <n>, /queue clear, /queue start, /queue stop";
/// `/queue` with nothing queued.
pub const EMPTY: &str = "queue: empty · /queue <task> adds one";

/// Where one task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting,
    Running,
    Done,
    Stopped,
    Failed,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Running => "running",
            State::Done => "done",
            State::Stopped => "stopped",
            State::Failed => "failed",
        }
    }

    /// The state a turn's stop word leaves its task in.
    pub fn after(stop: &str) -> State {
        match stop {
            "end_turn" => State::Done,
            "interrupted" | "stopped_by_you" => State::Stopped,
            _ => State::Failed,
        }
    }
}

/// One queued task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub text: String,
    pub state: State,
    /// What its turn spent, in micro-dollars (0 until it ran).
    pub spend: u64,
    /// Why a task the idle limit stopped was stopped (`no activity for 15
    /// min`).
    pub why: Option<String>,
    /// The goal the task runs until (`--goal`), when it has one.
    pub goal: Option<crate::goal::Spec>,
}

impl Task {
    /// The state as the list and the receipt say it: the state word, with
    /// the reason after it for a task the idle limit stopped (`stopped:
    /// no activity for 15 min`).
    pub fn state_text(&self) -> String {
        match &self.why {
            Some(w) => format!("{}: {w}", self.state.word()),
            None => self.state.word().to_string(),
        }
    }
}

/// A `/queue` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    List,
    Add(String),
    Drop(usize),
    Clear,
    Start,
    Stop,
}

/// Parses what follows `/queue`.
pub fn parse(arg: Option<&str>) -> Result<Cmd, String> {
    let Some(a) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        return Ok(Cmd::List);
    };
    let (verb, rest) = a.split_once(char::is_whitespace).unwrap_or((a, ""));
    let rest = rest.trim();
    Ok(match (verb, rest.is_empty()) {
        ("clear", true) => Cmd::Clear,
        ("start", true) => Cmd::Start,
        ("stop", true) => Cmd::Stop,
        ("drop", false) => match rest.parse::<usize>() {
            Ok(n) if n >= 1 => Cmd::Drop(n),
            _ => return Err(format!("unknown /queue drop {rest} · {USAGE}")),
        },
        ("drop", true) => return Err(format!("/queue drop takes a number · {USAGE}")),
        _ => Cmd::Add(a.to_string()),
    })
}

/// The tasks of a queue file: one per line, blank lines and `#` comments
/// skipped.
pub fn parse_file(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// The queue and whether it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Queue {
    pub tasks: Vec<Task>,
    /// Started and not stopped: the next waiting task runs when the
    /// session is idle.
    pub running: bool,
    /// The task whose turn runs now, and the session spend when it began.
    pub current: Option<(usize, u64)>,
    /// The queue was started: the receipt is shown once it stops.
    pub report_due: bool,
    /// The idle limit stopped the running task for this reason: its turn's
    /// end marks the task stopped with it, and the queue goes on.
    pub idle_stop: Option<String>,
}

impl Queue {
    pub fn add(&mut self, text: &str) -> usize {
        self.add_with(text, None)
    }

    /// Adds a task with its goal.
    pub fn add_with(&mut self, text: &str, goal: Option<crate::goal::Spec>) -> usize {
        self.tasks.push(Task {
            text: text.trim().to_string(),
            state: State::Waiting,
            spend: 0,
            why: None,
            goal,
        });
        self.tasks.len()
    }

    /// Drops task `n` (from 1); a running task cannot be dropped.
    pub fn drop_task(&mut self, n: usize) -> Result<Task, String> {
        let i = n.checked_sub(1).filter(|i| *i < self.tasks.len());
        let Some(i) = i else {
            return Err(format!("queue: no task {n}"));
        };
        if self.tasks[i].state == State::Running {
            return Err(format!(
                "queue: task {n} is running · /queue stop, then Ctrl-C"
            ));
        }
        if let Some((c, at)) = self.current
            && c > i
        {
            self.current = Some((c - 1, at));
        }
        Ok(self.tasks.remove(i))
    }

    /// Drops every task that is not running; how many went.
    pub fn clear(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.state == State::Running);
        if let Some((_, at)) = self.current {
            self.current = (!self.tasks.is_empty()).then_some((0, at));
        }
        before - self.tasks.len()
    }

    pub fn waiting(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.state == State::Waiting)
            .count()
    }

    /// The next waiting task, marked running from `spent`: its index and
    /// text.
    pub fn next(&mut self, spent: u64) -> Option<(usize, String)> {
        let i = self.tasks.iter().position(|t| t.state == State::Waiting)?;
        self.tasks[i].state = State::Running;
        self.current = Some((i, spent));
        Some((i, self.tasks[i].text.clone()))
    }

    /// The running task's turn ended with `stop`, the session at `spent`:
    /// its state, or `None` when no queue task ran. A stop by the user or
    /// the budget stops the queue too.
    pub fn finished(&mut self, stop: &str, spent: u64) -> Option<State> {
        let (i, at) = self.current.take()?;
        let state = State::after(stop);
        // A turn the idle limit cancelled stops its task, not the queue;
        // one that finished before the cancel landed is just done.
        let idle = self.idle_stop.take().filter(|_| state == State::Stopped);
        if let Some(t) = self.tasks.get_mut(i) {
            t.state = state;
            t.spend = spent.saturating_sub(at);
            t.why = idle.clone();
        }
        if (state == State::Stopped && idle.is_none()) || stop == "budget" {
            self.running = false;
        }
        Some(state)
    }

    /// Every task has run (none waits or runs).
    pub fn settled(&self) -> bool {
        self.current.is_none() && self.waiting() == 0
    }

    /// The line when a run of the queue ends: `queue: finished · 2 done
    /// · 1 failed`.
    pub fn summary_line(&self) -> String {
        let mut parts = Vec::new();
        for s in [State::Done, State::Failed, State::Stopped, State::Waiting] {
            let n = self.tasks.iter().filter(|t| t.state == s).count();
            if n > 0 {
                parts.push(format!("{n} {}", s.word()));
            }
        }
        if parts.is_empty() {
            "queue: finished".to_string()
        } else {
            format!("queue: finished · {}", parts.join(" · "))
        }
    }

    /// The `/queue` list: a heading, then `<n>  <state>  <text>` rows.
    pub fn lines(&self) -> Vec<String> {
        if self.tasks.is_empty() {
            return vec![EMPTY.to_string()];
        }
        let state = if self.running { "running" } else { "idle" };
        let n = self.tasks.len();
        let mut out = vec![format!(
            "queue · {n} {} · {state}",
            if n == 1 { "task" } else { "tasks" }
        )];
        for (i, t) in self.tasks.iter().enumerate() {
            out.push(format!(
                "  {:>2}  {:<7}  {}",
                i + 1,
                t.state_text(),
                crate::pane::shown(&clip(&t.text, TEXT_COLS))
            ));
        }
        out
    }

    /// The receipt's `queue` rows: `<n>  <state>  <text>  <spend>`.
    pub fn receipt_rows(&self) -> Vec<(usize, String, String, u64)> {
        self.tasks
            .iter()
            .enumerate()
            .map(|(i, t)| (i + 1, t.state_text(), t.text.clone(), t.spend))
            .collect()
    }
}

/// `text` on one line, cut to `cols` characters with `…`.
pub fn clip(text: &str, cols: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= cols {
        return one;
    }
    let mut s: String = one.chars().take(cols.saturating_sub(1)).collect();
    s.push_str(govrun_tui::glyph("…", "~"));
    s
}

/// The audit's words for a queue change (after `user · session · queue
/// · `).
pub fn added_flag(n: usize) -> String {
    format!("added task {n}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_form() {
        assert_eq!(parse(None), Ok(Cmd::List));
        assert_eq!(parse(Some("  ")), Ok(Cmd::List));
        assert_eq!(parse(Some("clear")), Ok(Cmd::Clear));
        assert_eq!(parse(Some("start")), Ok(Cmd::Start));
        assert_eq!(parse(Some("stop")), Ok(Cmd::Stop));
        assert_eq!(parse(Some("drop 2")), Ok(Cmd::Drop(2)));
        assert!(parse(Some("drop x")).is_err());
        assert!(parse(Some("drop 0")).is_err());
        assert!(parse(Some("drop")).is_err());
        assert_eq!(
            parse(Some("fix the flaky test")),
            Ok(Cmd::Add("fix the flaky test".into()))
        );
        // A task that starts with a verb word is still a task.
        assert_eq!(
            parse(Some("start the server and test it")),
            Ok(Cmd::Add("start the server and test it".into()))
        );
    }

    #[test]
    fn a_file_skips_blanks_and_comments() {
        let text = "# tonight\nfix the test\n\n  # skip\n  write docs  \n";
        assert_eq!(parse_file(text), vec!["fix the test", "write docs"]);
    }

    #[test]
    fn runs_in_order_and_records_state_and_spend() {
        let mut q = Queue::default();
        q.add("one");
        q.add("two");
        q.add("three");
        q.running = true;
        assert_eq!(q.next(0), Some((0, "one".into())));
        assert_eq!(q.finished("end_turn", 120), Some(State::Done));
        assert_eq!(q.next(120), Some((1, "two".into())));
        assert_eq!(q.finished("provider_error", 150), Some(State::Failed));
        assert!(q.running);
        assert_eq!(q.next(150), Some((2, "three".into())));
        assert_eq!(q.finished("interrupted", 150), Some(State::Stopped));
        assert!(!q.running);
        assert!(q.settled());
        assert_eq!(
            q.receipt_rows(),
            vec![
                (1, "done".into(), "one".into(), 120),
                (2, "failed".into(), "two".into(), 30),
                (3, "stopped".into(), "three".into(), 0),
            ]
        );
        assert_eq!(q.finished("end_turn", 0), None);
    }

    #[test]
    fn drop_and_clear_keep_the_running_task() {
        let mut q = Queue::default();
        for t in ["a", "b", "c"] {
            q.add(t);
        }
        q.next(0);
        assert!(q.drop_task(1).is_err());
        assert!(q.drop_task(9).is_err());
        assert_eq!(q.drop_task(2).unwrap().text, "b");
        assert_eq!(q.clear(), 1);
        assert_eq!(q.tasks.len(), 1);
        assert_eq!(q.current, Some((0, 0)));
        assert_eq!(q.finished("end_turn", 5), Some(State::Done));
    }

    #[test]
    fn the_list() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut q = Queue::default();
        assert_eq!(q.lines(), vec![EMPTY.to_string()]);
        q.add("fix the flaky test in the parser module and then run the whole suite");
        q.add("bump\nthe version");
        assert_eq!(
            q.lines(),
            vec![
                "queue · 2 tasks · idle".to_string(),
                "   1  waiting  fix the flaky test in the parser module and the…".to_string(),
                "   2  waiting  bump the version".to_string(),
            ]
        );
    }
}
