//! `govrun learn [--since 30d] [--json] [--apply 1,3,5] [--session <id>]`,
//! and `govrun learn --record` (the learning record).
//!
//! Prints the table (or the report as JSON), and with `--apply` writes the
//! numbered proposals. `--session` names the session log that gets the
//! note listing what was applied. The binary routes `govrun learn` here.

use std::io::Write;
use std::path::Path;

use chrono::{Duration, Utc};

use crate::analyse::Learner;
use crate::apply::{SAVED_PATH, load_saved, save_report};
use crate::input::{Inputs, parse_since};

/// The history window when `--since` is not given.
pub const DEFAULT_SINCE_DAYS: i64 = 30;

pub const USAGE: &str = "usage: govrun learn [--since 30d] [--json] [--apply 1,3,5] [--session <id>] | govrun learn --record";

/// Parsed arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub since: Duration,
    pub json: bool,
    pub apply: Vec<usize>,
    pub session: Option<String>,
    /// `--record`: print the learning record's section and nothing else.
    pub record: bool,
}

/// `1,3,5` (spaces allowed).
pub fn parse_numbers(s: &str) -> Result<Vec<usize>, String> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("--apply expects numbers like 1,3,5, got `{p}`"))
        })
        .collect()
}

/// The arguments after `learn`.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args {
        since: Duration::days(DEFAULT_SINCE_DAYS),
        json: false,
        apply: Vec::new(),
        session: None,
        record: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--since" => out.since = parse_since(&value("--since")?)?,
            "--apply" => out.apply = parse_numbers(&value("--apply")?)?,
            "--session" => out.session = Some(value("--session")?),
            "--json" => out.json = true,
            "--record" => out.record = true,
            "-h" | "--help" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(out)
}

/// Runs `govrun learn`; returns the exit code (0 ok, 1 an I/O error, 2 bad
/// arguments).
pub fn cli(args: &[String], workspace: &Path) -> i32 {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if a.record {
        return record_cli(workspace, &mut std::io::stdout().lock());
    }
    let inputs = match Inputs::load(workspace, Some(a.since), Utc::now()) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("govrun learn: {e}");
            return 1;
        }
    };
    let report = if a.apply.is_empty() {
        let report = Learner::analyse(&inputs);
        if workspace.join(".govrun").is_dir() {
            if let Err(e) = save_report(workspace, &inputs.fingerprint, &report) {
                eprintln!("govrun learn: could not save {SAVED_PATH}: {e}");
            }
        }
        report
    } else {
        // Apply what the user saw: the saved report, only while the
        // history it came from is unchanged.
        match load_saved(workspace) {
            Some(saved) if saved.fingerprint == inputs.fingerprint => saved.report,
            _ => {
                eprintln!("report changed · run govrun learn again");
                return 2;
            }
        }
    };
    let mut out = std::io::stdout().lock();
    if a.json {
        match serde_json::to_string_pretty(&report) {
            Ok(j) => {
                let _ = writeln!(out, "{j}");
            }
            Err(e) => {
                eprintln!("govrun learn: {e}");
                return 1;
            }
        }
    } else {
        let _ = write!(out, "{}", report.render_table());
    }
    if a.apply.is_empty() {
        return 0;
    }
    let applied = match Learner::apply(&report, &a.apply, workspace) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("govrun learn: {e}");
            return 1;
        }
    };
    let _ = write!(out, "{}", applied.render());
    if let Some(id) = &a.session {
        if !applied.is_empty() {
            if let Err(e) = Learner::log_note(workspace, id, 0, &applied) {
                eprintln!("govrun learn: session note: {e}");
                return 1;
            }
        }
    }
    0
}

/// `govrun learn --record`: the record section `/learn` shows, offline.
pub fn record_cli(workspace: &Path, out: &mut dyn Write) -> i32 {
    let rows = crate::record::load(workspace);
    for line in crate::record::render(&rows) {
        if writeln!(out, "{line}").is_err() {
            return 1;
        }
    }
    0
}
