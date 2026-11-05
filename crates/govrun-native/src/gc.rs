//! `/gc` in the pane: the drift list, then one y/n question per item that
//! carries a proposal, through the pane's ask overlay. `y` applies it
//! (brief edits through `drift`'s checked accept); nothing changes on `n`.
//! With the brief's `gc-on-exit: true`, the list is printed when the
//! session ends.

use govrun_agent::AskView;
use govrun_agent::sense::drift::{DriftProposal, DriftReport, collect};

use crate::Harness;
use crate::observer::PaneEvent;

/// The ask ids `/gc` uses: `gc-<item index>`.
const ASK_PREFIX: &str = "gc-";

/// A `/gc` review in progress.
pub(crate) struct GcReview {
    report: DriftReport,
    /// The item being asked about.
    at: usize,
}

impl GcReview {
    /// The next item from `from` with a proposal the pane can apply.
    fn next_from(&self, from: usize) -> Option<usize> {
        (from..self.report.items.len()).find(|i| {
            matches!(
                &self.report.items[*i].proposal,
                Some(p) if !matches!(p, DriftProposal::RetractFact { .. })
            )
        })
    }
}

impl Harness {
    /// `/gc`: prints the numbered list, then asks about the first item.
    pub(crate) fn gc_start(&mut self) {
        if self.pane.running {
            self.pane.apply(PaneEvent::Info(
                "a turn is running · /gc after it".to_string(),
            ));
            return;
        }
        let report = collect(&self.workspace, &[], &[]);
        for l in report.lines() {
            self.pane.apply(PaneEvent::Info(l));
        }
        let review = GcReview { report, at: 0 };
        match review.next_from(0) {
            Some(i) => {
                let mut review = review;
                review.at = i;
                self.gc_ask(&review);
                self.gc = Some(review);
            }
            None => self.gc = None,
        }
    }

    fn gc_ask(&mut self, r: &GcReview) {
        let item = &r.report.items[r.at];
        let fix = item.proposal.as_ref().map(|p| p.word()).unwrap_or_default();
        self.pane.apply(PaneEvent::Ask(AskView {
            ask_id: format!("{ASK_PREFIX}{}", r.at),
            subject: String::new(),
            tool: "gc".to_string(),
            summary: format!("{} · {} · {}", r.at + 1, item.kind.word(), item.text),
            reason: Some(format!("{fix}? y applies, n skips")),
            decision: None,
        }));
    }

    /// Answers a `/gc` question; false when `ask_id` is not one.
    pub(crate) fn gc_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        let Some(i) = ask_id
            .strip_prefix(ASK_PREFIX)
            .and_then(|n| n.parse::<usize>().ok())
        else {
            return false;
        };
        let Some(mut review) = self.gc.take() else {
            return false;
        };
        if review.at != i {
            self.gc = Some(review);
            return false;
        }
        if allow {
            let line = match review.report.accept(&self.workspace, i) {
                Ok(true) => format!("gc · {} applied", i + 1),
                Ok(false) => format!("gc · {} no longer applies · nothing changed", i + 1),
                Err(e) => format!("gc · {} not applied: {e}", i + 1),
            };
            self.pane.apply(PaneEvent::Info(line));
        }
        self.pane.drop_ask(ask_id);
        match review.next_from(i + 1) {
            Some(next) => {
                review.at = next;
                self.gc_ask(&review);
                self.gc = Some(review);
            }
            None => {
                self.pane.state_word = "ready".to_string();
                self.pane.apply(PaneEvent::Info("gc · done".to_string()));
            }
        }
        true
    }
}

/// The lines to print when the session ends with `gc-on-exit: true`.
pub(crate) fn exit_lines(agent: Option<&govrun_agent::Agent>) -> Vec<String> {
    agent.and_then(|a| a.gc_on_exit_lines()).unwrap_or_default()
}
