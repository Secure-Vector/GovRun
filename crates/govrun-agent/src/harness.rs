//! The harness hooks of the turn: guides before the model acts (step 0),
//! sensors after it edits (step 5d). The algorithm stays in [`crate::turn`];
//! this file holds the two hooks so the numbered steps there stay short.
//!
//! * First turn: the brief (or detected commands), the per-tool guidance
//!   and any restored sensor guides go into L0, pinned; each emits
//!   `GuideApplied` once per session.
//! * Every turn: the repository map is refreshed and sliced to the focus
//!   set (paths named in the input plus files edited this session) into L1.
//! * After the last edit of a response: the sensors run once; each report
//!   is a `SensorRan` event and an L4 entry, findings become one correction
//!   note, and the issue ledger pins a guide at the second fire of a rule
//!   and pauses the turn at the third.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use govrun_context::{EntryId, EntryKind, Layer};
use govrun_govern::Gate;
use std::time::Duration;

use govrun_sense::{
    Brief, Escalation, Finding, GuideLog, Guides, IssueLedger, RepoMap, SensorReport, SensorWatch,
    Sensors, correction,
};
use tokio_util::sync::CancellationToken;

use crate::observer::{NoteKind, SensorView, TurnObserver};
use crate::session::SessionLine;
use crate::{Agent, StopCause};

/// Cap of one sensor report in L4, in tokens.
pub const SENSOR_RESULT_TOKENS: u32 = 600;

/// Harness state for one session.
pub(crate) struct Harness {
    sensors: Sensors,
    pub(crate) issues: IssueLedger,
    guides: GuideLog,
    map: Option<RepoMap>,
    map_entry: Option<EntryId>,
    map_tokens: u32,
    focus: BTreeSet<PathBuf>,
    /// The brief's commands, for the strategist's command match.
    pub(crate) commands: govrun_sense::brief::Commands,
    /// The brief's `gc-on-exit: true`.
    pub(crate) gc_on_exit: bool,
    /// A test run failed earlier in this task (check-first: the check
    /// must be seen failing before a green run can end the turn).
    pub(crate) test_failed: bool,
    /// `[sensors]` from the repository policy and the user config.
    settings: SensorSettings,
    /// `sensors off · repo policy` was shown.
    off_noted: bool,
}

/// The sensor settings in force: `[sensors]` in `.govrun/policy.toml`,
/// with the user config's `[sensors]` winning key by key. `enabled =
/// false` turns the sensors after edits off (guides and the map stay);
/// `budget_secs` caps the total sensor time per tool result (default 60).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorSettings {
    pub enabled: bool,
    pub budget: Duration,
    /// Off because the repository policy said so and the user config did
    /// not say otherwise: the pane is told once.
    pub off_by_repo: bool,
}

impl Default for SensorSettings {
    fn default() -> Self {
        SensorSettings {
            enabled: true,
            budget: Duration::from_secs(govrun_sense::brief::DEFAULT_SENSOR_BUDGET),
            off_by_repo: false,
        }
    }
}

/// The keys of one `[sensors]` table, as written.
pub type SensorKeys = govrun_core::config::SensorsConfig;

/// Parses `[sensors]` from policy.toml text. Missing keys stay unset; an
/// unknown key or a bad value is an error. Text that does not parse gives
/// no keys (the policy loader reports it).
pub fn sensor_keys_from_toml(text: &str) -> Result<SensorKeys, String> {
    let mut out = SensorKeys::default();
    let Ok(doc) = text.parse::<toml::Table>() else {
        return Ok(out);
    };
    let Some(v) = doc.get("sensors") else {
        return Ok(out);
    };
    let t = v
        .as_table()
        .ok_or_else(|| "sensors: [sensors] must be a table".to_string())?;
    for (k, v) in t {
        match k.as_str() {
            "enabled" => {
                out.enabled = Some(
                    v.as_bool()
                        .ok_or_else(|| "sensors: enabled must be true or false".to_string())?,
                )
            }
            "budget_secs" => {
                let n = v
                    .as_integer()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| "sensors: budget_secs must be a positive integer".to_string())?;
                out.budget_secs = Some(n as u64);
            }
            other => return Err(format!("sensors: unknown key `{other}`")),
        }
    }
    Ok(out)
}

/// The settings from the repository's keys and the user's: each key the
/// user set wins; a zero budget counts as unset.
pub fn resolve_sensor_settings(repo: &SensorKeys, user: &SensorKeys) -> SensorSettings {
    let d = SensorSettings::default();
    let budget = user
        .budget_secs
        .filter(|n| *n > 0)
        .or(repo.budget_secs.filter(|n| *n > 0))
        .map_or(d.budget, Duration::from_secs);
    let enabled = user.enabled.or(repo.enabled).unwrap_or(true);
    SensorSettings {
        enabled,
        budget,
        off_by_repo: repo.enabled == Some(false) && user.enabled.is_none(),
    }
}

/// [`resolve_sensor_settings`] for policy text alone (no user config).
pub fn sensor_settings_from_toml(text: &str) -> Result<SensorSettings, String> {
    Ok(resolve_sensor_settings(
        &sensor_keys_from_toml(text)?,
        &SensorKeys::default(),
    ))
}

/// The settings for `workspace`: `[sensors]` from its
/// `.govrun/policy.toml` under the user config's `[sensors]`.
pub fn load_sensor_settings(workspace: &Path) -> Result<SensorSettings, String> {
    let repo = match std::fs::read_to_string(workspace.join(".govrun").join("policy.toml")) {
        Ok(text) => sensor_keys_from_toml(&text)?,
        Err(_) => SensorKeys::default(),
    };
    let user = govrun_core::config::Config::load()
        .map(|c| c.sensors)
        .unwrap_or_default();
    Ok(resolve_sensor_settings(&repo, &user))
}

/// The turn's cancel token and the pane, for one sensor pass.
struct Watch<'a> {
    cancel: &'a CancellationToken,
    observer: &'a dyn TurnObserver,
    /// The audit's record of each command's start and end.
    gate: &'a govrun_govern::Gate,
}

impl SensorWatch for Watch<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
    fn started(&self, command: &str) {
        self.gate.sensor_started(command);
        self.observer.sensor_started(command);
    }
    fn finished(&self, command: &str, report: &SensorReport) {
        let view = sensor_view(command, report);
        self.gate
            .sensor_finished(command, view.ok, Duration::from_millis(view.elapsed_ms));
        self.observer.sensor_finished(&view);
    }
    fn stopped(&self, command: &str, elapsed: Duration) {
        self.gate.sensor_finished(command, false, elapsed);
        self.observer.sensor_finished(&SensorView {
            command: command.to_string(),
            ok: false,
            elapsed_ms: elapsed.as_millis() as u64,
            first_line: "cancelled".to_string(),
            skipped: false,
        });
    }
}

/// The pane's row for one finished sensor command.
pub fn sensor_view(command: &str, r: &SensorReport) -> SensorView {
    let ok = !r.timed_out && r.exit == Some(0) && r.total() == 0;
    let first_line = if ok {
        String::new()
    } else if r.timed_out
        && r.findings
            .first()
            .is_some_and(|f| f.message.contains("sensor budget"))
    {
        "cut at budget".to_string()
    } else if let Some(f) = r.findings.first() {
        f.line().lines().next().unwrap_or("").to_string()
    } else if r.timed_out {
        "timed out".to_string()
    } else {
        match r.exit {
            Some(e) => format!("exit {e}"),
            None => "failed".to_string(),
        }
    };
    SensorView {
        command: command.to_string(),
        ok,
        elapsed_ms: r.duration.as_millis() as u64,
        first_line: govrun_sense::parse::clip(&govrun_sense::parse::redacted(&first_line)),
        skipped: false,
    }
}

/// [`sensor_view`] for a sensor that runs inside the harness (the structure
/// rules): it has no process and so no exit code, and passes when it found
/// nothing and was not cut.
pub fn in_process_view(command: &str, r: &SensorReport) -> SensorView {
    let mut view = sensor_view(command, r);
    if r.exit.is_none() && !r.timed_out && r.total() == 0 {
        view.ok = true;
        view.first_line.clear();
    }
    view
}

/// The check-first preface, before the first turn's task.
pub const CHECK_FIRST: &str = "Before editing, write the acceptance check for this task as a test (using the brief's test command) or a runnable assertion, run it to see it fail, then edit until it passes.";

/// The pause note for a rule that fired three times.
pub fn pause_note(rule: &str) -> String {
    format!("harness: {rule} fired three times · see .govrun/brief.md")
}

/// Paths in `input` that exist in the workspace, as absolute paths.
fn named_paths(ws: &Path, input: &str) -> Vec<PathBuf> {
    input
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']')
            })
            .trim_end_matches(['.', ':', '?', '!'])
        })
        .filter(|w| !w.is_empty() && (w.contains('/') || w.contains('.')))
        .filter_map(|w| {
            let p = Path::new(w);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                ws.join(p)
            };
            let abs = govrun_sense::brief::canonical(&abs);
            (abs.starts_with(ws) && abs.exists()).then_some(abs)
        })
        .collect()
}

/// At most `tokens` tokens (3.5 characters each), cut on a line.
fn cap_tokens(text: &str, tokens: u32) -> String {
    let max = tokens as usize * 7 / 2;
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    for line in text.lines() {
        if out.chars().count() + line.chars().count() + 1 > max.saturating_sub(16) {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out.push_str("\n(report capped)");
    out
}

impl Agent {
    /// One audit call off the runtime thread.
    pub(crate) async fn audit(&self, f: impl FnOnce(&Gate) + Send + 'static) {
        let gate = self.gate.clone();
        let _ = tokio::task::spawn_blocking(move || f(&gate)).await;
    }

    /// One session log line, off the runtime thread.
    async fn log_line(&self, line: SessionLine) {
        if let Err(e) = self.session.append_async(line).await {
            self.observer
                .note(NoteKind::Error, &format!("session log write failed: {e}"));
        }
    }

    async fn guide_applied(&self, source: &str, tokens: u32) {
        let source = source.to_string();
        self.audit(move |g| g.guide_applied(&source, tokens)).await;
    }

    /// Pushes a pinned L0 guide and reports it.
    async fn pin_guide(&mut self, source: &str, text: &str) {
        let id = self.ledger.push(
            Layer::StablePrefix,
            EntryKind::Guide {
                rule: source.to_string(),
            },
            text,
            Some(source.to_string()),
        );
        self.ledger.pin(id);
        let tokens = self.ledger.get(id).map_or(0, |e| e.tokens);
        if let Some(h) = self.harness.as_mut()
            && !h.guides.fresh(source, text)
        {
            return;
        }
        self.guide_applied(source, tokens).await;
    }

    /// Step 0: the project instruction files (`[brief] also`), read at
    /// the task boundary and at each prefix refresh. They share the
    /// brief's cap ([`govrun_sense::guides::BRIEF_TOKENS`], the brief
    /// first), are pinned in L0 after it, and each new or changed text is
    /// audited as `GuideApplied { source: "instructions:<path>" }`.
    pub(crate) async fn refresh_instructions(&mut self) {
        if !self.prefix_refresh
            || (self.cfg.instructions.is_empty() && self.instruction_entries.is_empty())
        {
            return;
        }
        let brief_tokens: u32 = self
            .ledger
            .entries()
            .iter()
            .filter(|e| {
                e.kind == EntryKind::Brief
                    || matches!(&e.kind, EntryKind::Guide { rule } if rule == "brief")
            })
            .map(|e| e.tokens)
            .sum();
        let budget = govrun_sense::guides::BRIEF_TOKENS.saturating_sub(brief_tokens);
        let ws = self.cfg.workspace.clone();
        let cwd = self
            .cfg
            .instructions_cwd
            .clone()
            .unwrap_or_else(|| ws.clone());
        let names = self.cfg.instructions.clone();
        let files = tokio::task::spawn_blocking(move || {
            govrun_sense::instructions::load(&ws, &cwd, &names, budget)
        })
        .await
        .unwrap_or_default();
        // A file gone or now out of budget empties its entry.
        let mut fresh: Vec<(String, u32)> = Vec::new();
        for (source, id, text) in self.instruction_entries.iter_mut() {
            if !files.iter().any(|f| &f.source == source) && !text.is_empty() {
                self.ledger.replace_text(*id, String::new());
                text.clear();
            }
        }
        for f in files {
            match self
                .instruction_entries
                .iter_mut()
                .find(|(s, _, _)| *s == f.source)
            {
                Some((_, id, text)) => {
                    if *text != f.text {
                        self.ledger.replace_text(*id, f.text.clone());
                        *text = f.text;
                        fresh.push((f.source, f.tokens));
                    }
                }
                None => {
                    let id = self.ledger.push(
                        Layer::StablePrefix,
                        EntryKind::Guide {
                            rule: f.source.clone(),
                        },
                        f.text.clone(),
                        Some(f.path.clone()),
                    );
                    self.ledger.pin(id);
                    self.instruction_entries
                        .push((f.source.clone(), id, f.text));
                    fresh.push((f.source, f.tokens));
                }
            }
        }
        for (source, tokens) in fresh {
            self.guide_applied(&source, tokens).await;
        }
    }

    /// Step 0 hook: set the harness up on the first turn, then refresh the
    /// repository map slice for this turn's focus.
    pub(crate) async fn harness_begin(&mut self, user_input: &str) {
        if !self.cfg.sensors {
            return;
        }
        // Canonical once: a workspace reached through a symlink (or a
        // Windows `\\?\` path) must compare equal to the tools' paths.
        let ws = govrun_sense::brief::canonical(&self.cfg.workspace);
        if self.harness.is_none() {
            let dir = ws.clone();
            let built = tokio::task::spawn_blocking(move || {
                let brief = Brief::load_or_detect(&dir);
                (brief, RepoMap::build(&dir))
            })
            .await;
            let Ok((brief, map)) = built else {
                return;
            };
            let brief = match brief {
                Ok(b) => b,
                Err(e) => {
                    self.observer.note(NoteKind::Error, &e.to_string());
                    Brief {
                        commands: Brief::detect(&ws),
                        ..Brief::default()
                    }
                }
            };
            // Dropped commands: the rest of the brief still applies.
            for w in &brief.warnings {
                self.observer
                    .note(NoteKind::Error, &format!("{w} (command skipped)"));
            }
            // `test` runs the brief's test command when it is a whole run
            // (no `{crate}` or `{file}` to fill); else the detected one.
            self.toolbox
                .set_test_command(brief.commands.test.clone().filter(|c| !c.contains('{')));
            let map_tokens = brief
                .options
                .map_tokens
                .unwrap_or(govrun_sense::brief::DEFAULT_MAP_TOKENS);
            let settings = load_sensor_settings(&ws).unwrap_or_else(|e| {
                self.observer.note(NoteKind::Error, &e);
                SensorSettings::default()
            });
            let issues = self.restored_issues.take().unwrap_or_default();
            let restored: BTreeSet<String> = issues.guides().into_iter().map(|(r, _)| r).collect();
            self.harness = Some(Harness {
                sensors: Sensors::new(&brief, &ws, self.cfg.sensor_timeout)
                    .with_env_allow(self.toolbox.env_allow().to_vec()),
                issues,
                guides: GuideLog::default(),
                map: Some(map),
                map_entry: None,
                map_tokens,
                focus: BTreeSet::new(),
                commands: brief.commands.clone(),
                gc_on_exit: brief.options.gc_on_exit,
                test_failed: false,
                settings,
                off_noted: false,
            });
            // Check-first: the first turn with a task asks for the
            // acceptance check before any edit, and a green test run after
            // an edit ends the turn.
            if brief.options.check_first && !user_input.trim().is_empty() {
                self.ledger.push(
                    Layer::RecentWindow,
                    EntryKind::Sensor {
                        tool: "check-first".to_string(),
                    },
                    CHECK_FIRST,
                    None,
                );
                self.cfg.stop_on_green = true;
            }
            // The session owner may already carry the brief verbatim.
            let has_brief = self
                .ledger
                .entries()
                .iter()
                .any(|e| e.kind == EntryKind::Brief);
            for block in Guides::compose(Some(&brief), &self.toolbox.specs(), "", "") {
                if has_brief && block.source == "brief" {
                    continue;
                }
                self.pin_guide(&block.source, &block.text).await;
            }
            // Sensor guides pinned before a resume follow the composed
            // guides, in rule order, as they did in the first session.
            for rule in restored {
                let text = self
                    .harness
                    .as_ref()
                    .and_then(|h| h.issues.rules.get(&rule))
                    .and_then(|s| s.guide.clone());
                if let Some(text) = text {
                    self.pin_guide(&format!("sensor:{rule}"), &text).await;
                }
            }
        }

        // The memory digest, reported when it changes.
        if let Some(id) = self.digest_entry
            && let Some(e) = self.ledger.get(id)
        {
            let (text, tokens) = (e.text.clone(), e.tokens);
            if let Some(h) = self.harness.as_mut()
                && !text.trim().is_empty()
                && h.guides.fresh("memory", &text)
            {
                self.guide_applied("memory", tokens).await;
            }
        }

        // The repository map slice for this turn.
        let Some(h) = self.harness.as_mut() else {
            return;
        };
        h.focus.extend(named_paths(&ws, user_input));
        // The slice is part of the cached prefix: kept until the next task
        // boundary or `refresh_prefix`.
        if h.map_entry.is_some() && !self.prefix_refresh {
            return;
        }
        let focus: Vec<PathBuf> = h.focus.iter().cloned().collect();
        let budget = h.map_tokens;
        let Some(mut map) = h.map.take() else {
            return;
        };
        let (map, slice) = tokio::task::spawn_blocking(move || {
            map.refresh();
            let s = map.slice(&focus, budget);
            (map, s)
        })
        .await
        .unwrap_or_else(|_| (RepoMap::build(&ws), String::new()));
        let Some(h) = self.harness.as_mut() else {
            return;
        };
        h.map = Some(map);
        let fresh = h.guides.fresh("repo-map", &slice);
        let id = match h.map_entry {
            Some(id) => {
                self.ledger.replace_text(id, slice.clone());
                id
            }
            None if !slice.is_empty() => {
                let id = self.ledger.push(
                    Layer::MemoryDigest,
                    EntryKind::RepoMap,
                    slice.clone(),
                    Some("repo-map".to_string()),
                );
                h.map_entry = Some(id);
                id
            }
            None => return,
        };
        if fresh && !slice.is_empty() {
            let tokens = self.ledger.get(id).map_or(0, |e| e.tokens);
            self.guide_applied("repo-map", tokens).await;
        }
    }

    /// Step 5d hook: after the last edit of a response, run the sensors
    /// once for the edited files, each shown on the pane as it runs,
    /// within the `[sensors]` budget. Returns `Stuck` when a rule fired a
    /// third time, `Interrupted` when `cancel` stopped a sensor.
    pub(crate) async fn sense(
        &mut self,
        turn: u32,
        files: Vec<PathBuf>,
        cancel: &CancellationToken,
    ) -> Option<StopCause> {
        if files.is_empty() || !self.cfg.sensors {
            return None;
        }
        let h = self.harness.as_mut()?;
        h.focus.extend(files.iter().cloned());
        if !h.settings.enabled {
            if h.settings.off_by_repo && !h.off_noted {
                h.off_noted = true;
                self.observer
                    .note(NoteKind::Sensor, "sensors off · repo policy");
            }
            return None;
        }
        if h.sensors.is_idle() {
            return None;
        }
        let budget = h.settings.budget;
        let watch = Watch {
            cancel,
            observer: self.observer.as_ref(),
            gate: self.gate.as_ref(),
        };
        let sensed = h
            .sensors
            .after_edit_watched(&files, &watch, Some(budget))
            .await;
        // The in-process structure report has no command row of its own.
        for r in sensed
            .reports
            .iter()
            .filter(|r| r.sensor == govrun_sense::Sensor::Structure)
        {
            let view = in_process_view("structure", r);
            self.gate.sensor_started("structure");
            self.gate
                .sensor_finished("structure", view.ok, Duration::from_millis(view.elapsed_ms));
            self.observer.sensor_started("structure");
            self.observer.sensor_finished(&view);
        }
        if !sensed.skipped.is_empty() {
            // Cut by the budget: each command recorded as not ok.
            for c in &sensed.skipped {
                self.gate.sensor_started(c);
                self.gate.sensor_finished(c, false, Duration::ZERO);
            }
            let command = sensed.skipped.join("; ");
            self.observer.sensor_started(&command);
            self.observer.sensor_finished(&SensorView {
                command,
                ok: false,
                elapsed_ms: 0,
                first_line: format!("skipped · sensor budget {} s", budget.as_secs()),
                skipped: true,
            });
        }
        let cancelled = sensed.cancelled;
        let reports = sensed.reports;
        let note = correction(&reports);
        let informational = govrun_sense::sensors::INFORMATIONAL;
        for r in &reports {
            let failed = r.timed_out
                || r.findings
                    .iter()
                    .any(|f| matches!(f.rule.as_str(), "not-run" | "unparsed" | "timeout"));
            let rules: Vec<String> = r
                .findings
                .iter()
                .map(|f| f.rule.clone())
                .filter(|x| !informational.contains(&x.as_str()))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            self.log_line(SessionLine::Sensor {
                turn,
                sensor: r.sensor.word().to_string(),
                findings: r.total(),
                failed,
                duration_ms: r.duration.as_millis() as u64,
                rules,
            })
            .await;
        }
        // Check-first: a clean test run after an edit is the acceptance
        // check going green, once the check was seen failing earlier.
        let is_test = |r: &&govrun_sense::SensorReport| r.sensor == govrun_sense::Sensor::Test;
        let passed = reports
            .iter()
            .filter(is_test)
            .any(|r| r.total() == 0 && r.exit == Some(0) && !r.timed_out);
        let failed_now = reports.iter().filter(is_test).any(|r| {
            // Not run, timed out or cut at the budget: never seen failing.
            let not_run = r.timed_out
                || r.exit.is_none()
                || r.findings
                    .iter()
                    .any(|f| matches!(f.rule.as_str(), "not-run" | "timeout"));
            !not_run && (r.exit != Some(0) || r.findings.iter().any(|f| f.rule != "unparsed"))
        });
        let failed_before = self.harness.as_ref().is_some_and(|h| h.test_failed);
        if failed_now && let Some(h) = self.harness.as_mut() {
            h.test_failed = true;
        }
        let green = self.cfg.stop_on_green && passed && failed_before;

        for r in &reports {
            let (word, n, summary) = (r.sensor.word(), r.total(), r.summary());
            let corrected = n > 0 && note.is_some();
            self.audit(move |g| g.sensor_ran(word, n, corrected, &summary))
                .await;
            self.ledger.push(
                Layer::LiveToolResults,
                EntryKind::SensorResult {
                    sensor: word.to_string(),
                },
                cap_tokens(&r.render(), SENSOR_RESULT_TOKENS),
                Some(format!("sensor {word}")),
            );
        }
        if let Some(text) = &note {
            self.ledger.push(
                Layer::RecentWindow,
                EntryKind::Sensor {
                    tool: "sensor".to_string(),
                },
                text.clone(),
                None,
            );
            self.log_line(SessionLine::Note {
                turn,
                text: text.clone(),
            })
            .await;
        }

        let findings: Vec<Finding> = reports.into_iter().flat_map(|r| r.findings).collect();
        let ws = govrun_sense::brief::canonical(&self.cfg.workspace);
        let edited: Vec<PathBuf> = files
            .iter()
            .map(|f| PathBuf::from(govrun_sense::brief::rel(&ws, f)))
            .collect();
        let (escalations, records) = self
            .harness
            .as_mut()?
            .issues
            .observe(&findings, &edited, turn);
        for record in records {
            self.log_line(SessionLine::Issue {
                turn,
                issue: record,
            })
            .await;
        }
        let mut stop = None;
        for e in escalations {
            match e {
                Escalation::Pin { rule, text } => {
                    self.pin_guide(&format!("sensor:{rule}"), &text).await;
                    self.observer
                        .note(NoteKind::Guide, &format!("guide pinned · {rule}"));
                    // A guide pinned mid-session changes L0.
                    self.observer.note(
                        NoteKind::Compaction,
                        "context: prefix changed · cache will rebuild",
                    );
                }
                Escalation::Pause { rule } => {
                    let text = pause_note(&rule);
                    self.observer.note(NoteKind::Stuck, &text);
                    self.log_line(SessionLine::Note {
                        turn,
                        text: text.clone(),
                    })
                    .await;
                    stop = Some(StopCause::Stuck);
                }
            }
        }
        if cancelled {
            return Some(StopCause::Interrupted);
        }
        if stop.is_none() && green {
            self.observer
                .note(NoteKind::Sensor, "acceptance check green");
            return Some(StopCause::EndTurn);
        }
        stop
    }

    /// With the brief's `gc-on-exit: true`, the `/gc` lines for the owner
    /// to show when the session ends; `None` when the option is off or
    /// nothing drifted (a session end prints nothing then).
    pub fn gc_on_exit_lines(&self) -> Option<Vec<String>> {
        let h = self.harness.as_ref().filter(|h| h.gc_on_exit)?;
        let ws = govrun_sense::brief::canonical(&self.cfg.workspace);
        let report = govrun_sense::drift::collect(&ws, &[], &h.issues.proposals());
        (!report.items.is_empty()).then(|| report.lines())
    }

    /// Brief rules the session suggests (rules that fired at least twice).
    /// Nothing is written to the brief.
    pub fn issue_proposals(&self) -> Vec<govrun_sense::Proposal> {
        self.harness
            .as_ref()
            .map(|h| h.issues.proposals())
            .or_else(|| self.restored_issues.as_ref().map(IssueLedger::proposals))
            .unwrap_or_default()
    }
}
