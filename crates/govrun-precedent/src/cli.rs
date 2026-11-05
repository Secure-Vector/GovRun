//! `govrun precedent [--task "<text>"] [--json]`: what recall would hand
//! the model for a task, or the index when no task is given.

use std::io::Write;
use std::path::Path;

use crate::Precedent;
use crate::index::Index;
use crate::recall::RecallOpts;

pub const USAGE: &str = "usage: govrun precedent [--task \"<text>\"] [--json]";

/// Runs `govrun precedent`; 0 ok, 1 an I/O error, 2 bad arguments.
pub fn cli(args: &[String], workspace: &Path) -> i32 {
    let mut task: Option<String> = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.split_once('=') {
            Some(("--task", v)) => task = Some(v.to_string()),
            _ => match a.as_str() {
                "--task" => match it.next() {
                    Some(v) => task = Some(v.clone()),
                    None => {
                        eprintln!("--task needs a value\n{USAGE}");
                        return 2;
                    }
                },
                "--json" => json = true,
                other => {
                    eprintln!("unknown argument `{other}`\n{USAGE}");
                    return 2;
                }
            },
        }
    }
    let mut out = std::io::stdout().lock();
    let Some(task) = task else {
        let entries = match Index::load(workspace) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("govrun precedent: {e}");
                return 1;
            }
        };
        if json {
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string(&entries).unwrap_or_default()
            );
        } else {
            let _ = writeln!(
                out,
                "{} indexed task{}",
                entries.len(),
                if entries.len() == 1 { "" } else { "s" }
            );
            for e in entries.iter().rev().take(10) {
                let task: String = govrun_learn::clean::display(&e.task)
                    .chars()
                    .take(60)
                    .collect();
                let _ = writeln!(
                    out,
                    "{} · {} · {}",
                    e.finished.format("%Y-%m-%d"),
                    e.outcome.word(),
                    task
                );
            }
        }
        return 0;
    };
    let recall = Precedent::recall(workspace, &task, RecallOpts::default());
    if json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&recall).unwrap_or_default()
        );
    } else {
        match &recall {
            Some(r) => {
                let _ = writeln!(out, "{}", r.summary_line());
                let _ = write!(out, "{}", r.render());
            }
            None => {
                let _ = writeln!(out, "no similar task in the index");
            }
        }
    }
    0
}
