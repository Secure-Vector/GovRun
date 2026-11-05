//! `/jobs` in the pane: the commands the agent left running (`job start`),
//! read from any screen, stopped from the first one only (an attached
//! screen is refused by [`crate::screens::refused_slash`]). A stop here is
//! recorded in the audit as `job stopped · user`.

use govrun_tools::tools::job::{JobInfo, bytes_word};

use crate::Harness;
use crate::observer::PaneEvent;
use crate::slash::JobsArg;

/// Lines of a job's tail `/jobs read` shows at most.
pub const TAIL_LINES: usize = 20;

/// `/jobs`'s lines: one per job, oldest first.
pub fn jobs_lines(list: &[JobInfo]) -> Vec<String> {
    if list.is_empty() {
        return vec!["jobs: none started in this session".to_string()];
    }
    list.iter()
        .map(|j| {
            let at = chrono::DateTime::<chrono::Local>::from(j.started).format("%H:%M");
            format!(
                "{} · {} · {} · {} · started {at}",
                j.id,
                j.name,
                j.state(),
                bytes_word(j.bytes)
            )
        })
        .collect()
}

/// `/jobs read <id>`'s lines: the head line, then the last
/// [`TAIL_LINES`] lines of output.
pub fn tail_lines(id: &str, tail: Option<String>) -> Vec<String> {
    let Some(tail) = tail else {
        return vec![format!("jobs: no job {id} · /jobs lists them")];
    };
    let lines: Vec<&str> = tail.lines().collect();
    let from = lines.len().saturating_sub(TAIL_LINES);
    let mut out = vec![format!("job {id} · last {} lines", lines.len() - from)];
    out.extend(lines[from..].iter().map(|l| format!("  {l}")));
    out
}

impl Harness {
    /// At the session's start: stops what a dead session left running in
    /// this workspace (each audited as `job stopped · left over from
    /// session <id>`), then lists this session's own jobs from now on.
    pub(crate) fn jobs_begin(&mut self) {
        let dir = crate::jobs_ledger_dir(&self.workspace);
        let left = govrun_tools::tools::job::sweep_left_over(&dir);
        if let Some(g) = self.gate_now() {
            for l in &left {
                g.job_stopped(
                    &format!("left over from session {}", l.session),
                    &format!("pid {}", l.pid),
                    &l.what,
                );
            }
        }
        if !left.is_empty() {
            self.pane.apply(PaneEvent::Info(format!(
                "jobs: {} left running by an earlier session, stopped",
                left.len()
            )));
        }
        let _ = self.jobs.keep_ledger(&dir, &self.task_id.to_string());
    }

    /// `/jobs`, `/jobs read <id>`, `/jobs stop <id>`.
    pub(crate) fn jobs_cmd(&mut self, arg: JobsArg) {
        match arg {
            JobsArg::List => {
                for l in jobs_lines(&self.jobs.list()) {
                    self.pane.apply(PaneEvent::Info(l));
                }
            }
            JobsArg::Read(id) => {
                let tail = self.jobs.tail(&id, 16 * 1024);
                for l in tail_lines(&id, tail) {
                    self.pane.apply(PaneEvent::Info(l));
                }
            }
            JobsArg::Stop(id) => {
                let (jobs, gate) = (self.jobs.clone(), self.gate_now());
                // TERM, then KILL after five seconds: off this thread.
                self.read_off_thread(move || match jobs.stop(&id) {
                    Some(j) => {
                        if let Some(g) = gate {
                            g.job_stopped("user", &j.id, &j.command);
                        }
                        vec![format!("jobs: {} stopped · {}", j.id, j.state())]
                    }
                    None => vec![format!("jobs: no job {id} · /jobs lists them")],
                });
            }
        }
    }
}
