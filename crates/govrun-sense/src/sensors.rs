//! Sensors: after the model edits, the project's own formatter, linter,
//! type checker and the narrowest test target run, and the structure rules
//! are checked in process. Output becomes capped, structured findings and
//! one self-correction message; raw compiler text never reaches the model.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;

use crate::brief::{self, Brief, Commands, StructureRule};
use crate::parse;
use govrun_tools::tools::bash;

/// Findings kept per report; the rest are counted in `more`.
pub const FINDINGS_CAP: usize = 20;

/// Longest correction message, in characters.
pub const CORRECTION_CHARS: usize = 1_200;

/// Rules that report what happened rather than a mistake the model made;
/// they never count toward promotion.
pub const INFORMATIONAL: [&str; 4] = ["formatted", "timeout", "unparsed", "not-run"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sensor {
    Fmt,
    Lint,
    Typecheck,
    Test,
    Structure,
}

impl Sensor {
    pub fn word(self) -> &'static str {
        match self {
            Sensor::Fmt => "fmt",
            Sensor::Lint => "lint",
            Sensor::Typecheck => "typecheck",
            Sensor::Test => "test",
            Sensor::Structure => "structure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub sensor: Sensor,
    /// For example `clippy::needless_clone`, `E0425`, `max-file-lines`.
    pub rule: String,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    /// One line, at most 160 characters.
    pub message: String,
    pub hint: Option<String>,
}

impl Finding {
    /// `<rule> · <file>:<line> · <message> · hint: <hint>`
    pub fn line(&self) -> String {
        let mut s = self.rule.clone();
        if let Some(f) = &self.file {
            s.push_str(" · ");
            s.push_str(&f.to_string_lossy().replace('\\', "/"));
            if let Some(n) = self.line {
                s.push_str(&format!(":{n}"));
            }
        }
        s.push_str(" · ");
        s.push_str(&self.message);
        if let Some(h) = &self.hint {
            s.push_str(" · hint: ");
            s.push_str(h);
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensorReport {
    pub sensor: Sensor,
    /// The command as run; empty for in-process sensors.
    pub command: String,
    pub exit: Option<i32>,
    pub duration: Duration,
    /// At most [`FINDINGS_CAP`]; the rest are counted in `more`.
    pub findings: Vec<Finding>,
    pub more: u32,
    pub timed_out: bool,
}

impl SensorReport {
    /// Findings including the ones past the cap.
    pub fn total(&self) -> u32 {
        self.findings.len() as u32 + self.more
    }

    /// `lint · 2 findings · cargo clippy … · exit 1 · 3.2s`
    pub fn summary(&self) -> String {
        let n = self.total();
        let mut s = format!(
            "{} · {} finding{}",
            self.sensor.word(),
            n,
            if n == 1 { "" } else { "s" }
        );
        if !self.command.is_empty() {
            s.push_str(&format!(
                " · {}",
                parse::clip(&parse::redacted(&self.command))
            ));
        }
        if self.timed_out {
            s.push_str(" · timed out");
        } else if let Some(e) = self.exit {
            s.push_str(&format!(" · exit {e}"));
        }
        s.push_str(&format!(" · {:.1}s", self.duration.as_secs_f64()));
        s
    }

    /// The report as a ledger entry: the summary line, then one line per
    /// finding.
    pub fn render(&self) -> String {
        let mut s = self.summary();
        for f in &self.findings {
            s.push_str("\n- ");
            s.push_str(&f.line());
        }
        if self.more > 0 {
            s.push_str(&format!("\n(and {} more)", self.more));
        }
        parse::redacted(&s)
    }

    fn capped(sensor: Sensor, command: String, findings: Vec<Finding>) -> SensorReport {
        let mut unique: Vec<Finding> = Vec::new();
        for f in findings {
            if !unique.contains(&f) {
                unique.push(f);
            }
        }
        let more = unique.len().saturating_sub(FINDINGS_CAP) as u32;
        unique.truncate(FINDINGS_CAP);
        SensorReport {
            sensor,
            command,
            exit: None,
            duration: Duration::ZERO,
            findings: unique,
            more,
            timed_out: false,
        }
    }
}

/// What a finished command produced.
struct Ran {
    command: String,
    exit: Option<i32>,
    output: String,
    duration: Duration,
    timed_out: bool,
    /// The process never started.
    not_started: bool,
    /// Killed because the pass was cancelled.
    cancelled: bool,
    /// Cut at the pass's sensor budget rather than the command timeout.
    budget_cut: bool,
}

/// Watches one sensor pass: cancellation, and each command as it starts
/// and ends (`command` as the pane shows it: `cargo clippy -p govrun-view`).
pub trait SensorWatch: Send + Sync {
    /// Polled before each command and about every 100 ms while one runs.
    fn cancelled(&self) -> bool {
        false
    }
    fn started(&self, _command: &str) {}
    fn finished(&self, _command: &str, _report: &SensorReport) {}
    /// The command was killed because the pass was cancelled; it has no
    /// report.
    fn stopped(&self, _command: &str, _elapsed: Duration) {}
}

/// A watch that never cancels and reports nothing.
pub struct Unwatched;

impl SensorWatch for Unwatched {}

/// What a watched pass did.
#[derive(Debug, Clone, Default)]
pub struct Sensed {
    /// The finished commands' reports, then the structure report.
    pub reports: Vec<SensorReport>,
    /// The pass was cancelled; the running command was killed and its
    /// report dropped.
    pub cancelled: bool,
    /// The sensor budget ran out (a command was cut or skipped).
    pub budget_hit: bool,
    /// Commands not run because the budget ran out, as shown.
    pub skipped: Vec<String>,
}

/// One pass's cancellation and budget deadline.
struct Ctl<'a> {
    watch: &'a dyn SensorWatch,
    deadline: Option<tokio::time::Instant>,
}

impl Ctl<'_> {
    fn spent(&self) -> bool {
        self.deadline
            .is_some_and(|d| tokio::time::Instant::now() >= d)
    }
}

/// One planned command.
struct Job {
    sensor: Sensor,
    /// The command as configured.
    cmd: String,
    /// As the pane shows it.
    shown: String,
    /// The argvs to run (several for tests), or why it was refused.
    argv: Result<Vec<Vec<String>>, brief::BriefError>,
    files: Vec<PathBuf>,
    env: Vec<(String, std::ffi::OsString)>,
    /// The Python syntax check: its failure never skips the tests.
    syntax_only: bool,
}

impl Job {
    fn new(
        sensor: Sensor,
        cmd: &str,
        argv: Result<Vec<Vec<String>>, brief::BriefError>,
        files: Vec<PathBuf>,
    ) -> Job {
        let shown = match &argv {
            Ok(runs) => runs
                .iter()
                .map(|a| shown(a))
                .collect::<Vec<_>>()
                .join(" && "),
            Err(_) => parse::clip(cmd),
        };
        Job {
            sensor,
            cmd: cmd.to_string(),
            shown: parse::redacted(&shown),
            argv,
            files,
            env: Vec::new(),
            syntax_only: false,
        }
    }
}

/// `argv` as the pane shows it: without `--message-format json`, and a
/// cargo command without the tool flags after `--`.
fn shown(argv: &[String]) -> String {
    let cargo = argv.first().is_some_and(|w| w == "cargo");
    let mut out: Vec<String> = Vec::new();
    let mut skip = false;
    for w in argv {
        if skip {
            skip = false;
            continue;
        }
        if w == "--message-format" {
            skip = true;
            continue;
        }
        if w.starts_with("--message-format=") {
            continue;
        }
        if cargo && w == "--" {
            break;
        }
        out.push(w.clone());
    }
    brief::display(&out)
}

/// A per-user folder under the temp dir for the caches sensor tools
/// write: `govrun-sensor-cache-<uid>` (Unix: the home folder's owner).
fn cache_dir() -> PathBuf {
    #[cfg(unix)]
    let who = {
        use std::os::unix::fs::MetadataExt;
        std::env::var_os("HOME")
            .and_then(|h| std::fs::metadata(h).ok())
            .map(|m| m.uid().to_string())
    };
    #[cfg(not(unix))]
    let who: Option<String> = None;
    let who = who
        .or_else(|| {
            std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .ok()
        })
        .map(|w| {
            w.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "user".to_string());
    std::env::temp_dir().join(format!("govrun-sensor-cache-{who}"))
}

/// The environment Python sensors run with: byte code, mypy, ruff and
/// pytest caches outside the workspace.
fn python_env() -> Vec<(String, std::ffi::OsString)> {
    let base = cache_dir();
    vec![
        (
            "PYTHONPYCACHEPREFIX".to_string(),
            base.join("pycache").into_os_string(),
        ),
        (
            "MYPY_CACHE_DIR".to_string(),
            base.join("mypy").into_os_string(),
        ),
        (
            "RUFF_CACHE_DIR".to_string(),
            base.join("ruff").into_os_string(),
        ),
        ("PYTEST_ADDOPTS".to_string(), "-p no:cacheprovider".into()),
    ]
}

/// Whether `program` is a file in one of PATH's absolute folders.
fn on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{program}.exe"), program.to_string()]
    } else {
        vec![program.to_string()]
    };
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .any(|d| names.iter().any(|n| d.join(n).is_file()))
}

pub struct Sensors {
    workspace: PathBuf,
    commands: Commands,
    structure: Vec<StructureRule>,
    never_touch: Vec<globset::GlobMatcher>,
    timeout: Duration,
    env_allow: Vec<String>,
    /// The commands detection finds here, to tell a detected command
    /// (narrowed to the edited crates) from one the brief wrote.
    detected: Commands,
}

impl Sensors {
    /// Sensors for `brief` (a loaded brief, or one holding detected
    /// commands only). The brief's `sensor-timeout` wins over `timeout`.
    pub fn new(brief: &Brief, workspace: &Path, timeout: Duration) -> Sensors {
        let timeout = brief
            .options
            .sensor_timeout
            .map(Duration::from_secs)
            .unwrap_or(timeout);
        Sensors {
            workspace: brief::canonical(workspace),
            env_allow: Vec::new(),
            detected: Brief::detect(workspace),
            commands: brief.commands.clone(),
            structure: brief.structure.clone(),
            never_touch: brief
                .never_touch
                .iter()
                .map(|g| g.compile_matcher())
                .collect(),
            timeout,
        }
    }

    /// Extra environment names sensor children may receive (the user's
    /// `env_allow`); secret-looking names are still dropped.
    pub fn with_env_allow(mut self, names: Vec<String>) -> Sensors {
        self.env_allow = names;
        self
    }

    pub fn commands(&self) -> &Commands {
        &self.commands
    }

    /// Whether any sensor would run.
    pub fn is_idle(&self) -> bool {
        self.commands.is_empty() && self.structure.is_empty() && self.never_touch.is_empty()
    }

    /// Runs fmt, lint, typecheck, then the narrowest tests for `files`, and
    /// the structure rules. A failing lint or typecheck skips the tests; a
    /// clippy lint skips `cargo check` (clippy already type-checks). A
    /// command runs only for the files its toolchain owns ([`brief::owns`]).
    pub async fn after_edit(&self, files: &[PathBuf]) -> Vec<SensorReport> {
        self.after_edit_watched(files, &Unwatched, None)
            .await
            .reports
    }

    /// [`Sensors::after_edit`] under `watch`: each command is announced
    /// before it runs and after it ends, `watch.cancelled()` is polled
    /// about every 100 ms (a cancelled command is killed with its process
    /// group and the pass ends), and with `budget` the whole pass is
    /// capped: a command is cut at the budget and the ones after it are
    /// skipped.
    pub async fn after_edit_watched(
        &self,
        files: &[PathBuf],
        watch: &dyn SensorWatch,
        budget: Option<Duration>,
    ) -> Sensed {
        let files = self.absolute(files);
        let mut sensed = Sensed::default();
        if files.is_empty() {
            return sensed;
        }
        let ctl = Ctl {
            watch,
            deadline: budget.map(|b| tokio::time::Instant::now() + b),
        };
        let mut broken = false;
        for job in self.plan(&files) {
            if job.sensor == Sensor::Test && broken {
                continue;
            }
            if watch.cancelled() {
                sensed.cancelled = true;
                return sensed;
            }
            if ctl.spent() {
                sensed.budget_hit = true;
                sensed.skipped.push(job.shown);
                continue;
            }
            watch.started(&job.shown);
            let began = Instant::now();
            let Some(r) = self.run_job(&job, &ctl, &mut sensed.skipped).await else {
                watch.stopped(&job.shown, began.elapsed());
                sensed.cancelled = true;
                return sensed;
            };
            sensed.budget_hit |= !sensed.skipped.is_empty();
            watch.finished(&job.shown, &r);
            if matches!(job.sensor, Sensor::Lint | Sensor::Typecheck) && !job.syntax_only {
                broken |= failed(&r);
            }
            sensed.budget_hit |= r.timed_out && ctl.spent();
            sensed.reports.push(r);
        }
        if !self.structure.is_empty() || !self.never_touch.is_empty() {
            sensed.reports.push(self.structure(&files));
        }
        sensed
    }

    /// The commands [`Sensors::after_edit`] would run for `files`, as the
    /// pane shows them (`cargo clippy -p govrun-view`); the tests only
    /// when nothing before them fails.
    pub fn planned(&self, files: &[PathBuf]) -> Vec<String> {
        self.plan(&self.absolute(files))
            .into_iter()
            .map(|j| j.shown)
            .collect()
    }

    fn absolute(&self, files: &[PathBuf]) -> Vec<PathBuf> {
        files
            .iter()
            .map(|f| {
                if f.is_absolute() {
                    f.clone()
                } else {
                    self.workspace.join(f)
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The command jobs for `files`, in order: fmt, lint, typecheck, the
    /// Python syntax check for `.py` files no command owns, then tests.
    fn plan(&self, files: &[PathBuf]) -> Vec<Job> {
        let owned = |cmd: &str| -> Vec<PathBuf> {
            match brief::owns(cmd) {
                Some(o) => files
                    .iter()
                    .filter(|f| brief::is_owned(o, f))
                    .cloned()
                    .collect(),
                None => files.to_vec(),
            }
        };
        let mut jobs = Vec::new();
        if let Some(cmd) = &self.commands.fmt {
            let f = owned(cmd);
            if !f.is_empty() {
                let argv = brief::resolve(cmd, &self.workspace, f.first()).map(|a| vec![a]);
                jobs.push(Job::new(Sensor::Fmt, cmd, argv, f));
            }
        }
        let clippy = self
            .commands
            .lint
            .as_deref()
            .is_some_and(|c| c.trim_start().starts_with("cargo clippy"));
        if let Some(cmd) = &self.commands.lint {
            let f = owned(cmd);
            if !f.is_empty() {
                let argv = brief::resolve(cmd, &self.workspace, f.first())
                    .map(|a| vec![with_json(self.scoped(cmd, a, &f))]);
                jobs.push(Job::new(Sensor::Lint, cmd, argv, f));
            }
        }
        if let Some(cmd) = &self.commands.typecheck {
            let cargo_check = cmd.trim_start().starts_with("cargo check");
            let f = owned(cmd);
            if !(clippy && cargo_check) && !f.is_empty() {
                let argv = brief::resolve(cmd, &self.workspace, f.first())
                    .map(|a| vec![with_json(self.scoped(cmd, a, &f))]);
                jobs.push(Job::new(Sensor::Typecheck, cmd, argv, f));
            }
        }
        if let Some(job) = self.py_compile(files) {
            jobs.push(job);
        }
        // Python tools keep their caches out of the workspace.
        for j in &mut jobs {
            if brief::owns(&j.cmd) == Some(brief::OWNS_PYTHON) && j.env.is_empty() {
                j.env = python_env();
            }
        }
        if let Some(cmd) = &self.commands.test {
            let f = owned(cmd);
            if !f.is_empty() {
                let mut runs: Vec<Vec<String>> = Vec::new();
                let mut err = None;
                for file in &f {
                    match self.narrow(cmd, file) {
                        Ok(a) => {
                            if !runs.contains(&a) {
                                runs.push(a);
                            }
                        }
                        Err(e) => {
                            err = Some(e);
                            break;
                        }
                    }
                }
                let argv = match err {
                    Some(e) => Err(e),
                    None => Ok(runs),
                };
                jobs.push(Job::new(Sensor::Test, cmd, argv, f));
            }
        }
        jobs
    }

    /// `python3 -m py_compile <files>` for edited `.py` files no command
    /// owns, when `python3` is on PATH; its byte code goes to a folder
    /// under the temp dir, never into the workspace.
    fn py_compile(&self, files: &[PathBuf]) -> Option<Job> {
        let cmds = [
            &self.commands.fmt,
            &self.commands.lint,
            &self.commands.typecheck,
            &self.commands.test,
        ];
        let py: Vec<PathBuf> = files
            .iter()
            .filter(|f| f.extension().is_some_and(|e| e == "py"))
            .filter(|f| {
                !cmds.iter().any(|c| {
                    c.as_deref()
                        .is_some_and(|c| brief::owns(c).is_none_or(|o| brief::is_owned(o, f)))
                })
            })
            .cloned()
            .collect();
        if py.is_empty() || !on_path("python3") {
            return None;
        }
        let mut argv = vec![
            "python3".to_string(),
            "-m".to_string(),
            "py_compile".to_string(),
        ];
        argv.extend(py.iter().map(|f| brief::rel(&self.workspace, f)));
        let cmd = brief::display(&argv);
        let mut job = Job::new(Sensor::Typecheck, &cmd, Ok(vec![argv]), py);
        job.syntax_only = true;
        job.env = python_env();
        Some(job)
    }

    /// A detected `cargo clippy|check --workspace` narrowed to the crates
    /// owning `files` (`-p a -p b`) in a workspace of several members; a
    /// command the brief wrote itself runs as written.
    fn scoped(&self, cmd: &str, argv: Vec<String>, files: &[PathBuf]) -> Vec<String> {
        let detected = [&self.detected.lint, &self.detected.typecheck]
            .iter()
            .any(|d| d.as_deref() == Some(cmd));
        let cargo = argv.first().is_some_and(|w| w == "cargo")
            && argv
                .get(1)
                .is_some_and(|w| matches!(w.as_str(), "clippy" | "check"));
        if !detected || !cargo || !argv.iter().any(|w| w == "--workspace") {
            return argv;
        }
        let Some(packages) = brief::scope_packages(&self.workspace, files) else {
            return argv;
        };
        let mut out = Vec::with_capacity(argv.len() + packages.len() * 2);
        for w in argv {
            if w == "--workspace" {
                for p in &packages {
                    out.push("-p".to_string());
                    out.push(p.clone());
                }
            } else {
                out.push(w);
            }
        }
        out
    }

    /// Runs one job; `None` when it was cancelled.
    async fn run_job(
        &self,
        job: &Job,
        ctl: &Ctl<'_>,
        skipped: &mut Vec<String>,
    ) -> Option<SensorReport> {
        let runs = match &job.argv {
            Ok(r) => r,
            Err(e) => return Some(refused(job.sensor, &job.cmd, e)),
        };
        match job.sensor {
            Sensor::Fmt => self.fmt(&runs[0], &job.files, &job.env, ctl).await,
            Sensor::Test => self.test(runs, &job.env, ctl, skipped).await,
            s => self.check(s, &runs[0], &job.env, ctl).await,
        }
    }

    /// The structured self-correction message, or None without findings.
    pub fn correction(&self, reports: &[SensorReport]) -> Option<String> {
        correction(reports)
    }

    async fn fmt(
        &self,
        argv: &[String],
        files: &[PathBuf],
        env: &[(String, std::ffi::OsString)],
        ctl: &Ctl<'_>,
    ) -> Option<SensorReport> {
        let gofmt_list = argv.first().is_some_and(|w| w.ends_with("gofmt"))
            && argv.iter().any(|w| w == "-l")
            && !argv.iter().any(|w| w == "-w");
        let check_mode = gofmt_list
            || argv
                .iter()
                .any(|w| matches!(w.as_str(), "--check" | "--diff" | "-d"));
        let before: Vec<Option<Vec<u8>>> = files.iter().map(|f| std::fs::read(f).ok()).collect();
        let ran = self.exec(argv, env, ctl).await;
        if ran.cancelled {
            return None;
        }
        let mut findings = Vec::new();
        if let Some(f) = not_run(Sensor::Fmt, &ran) {
            findings.push(f);
        } else if check_mode || ran.exit != Some(0) {
            findings = self.listed(&ran, gofmt_list);
            if findings.is_empty() && (ran.exit != Some(0) || !gofmt_list) {
                findings = self.findings(Sensor::Fmt, &ran);
            }
        } else {
            for (f, old) in files.iter().zip(before) {
                let now = std::fs::read(f).ok();
                if old.is_some() && now != old {
                    findings.push(Finding {
                        sensor: Sensor::Fmt,
                        rule: "formatted".to_string(),
                        file: Some(PathBuf::from(brief::rel(&self.workspace, f))),
                        line: None,
                        message: "the formatter rewrote this file".to_string(),
                        hint: Some("read the current lines before the next edit".to_string()),
                    });
                }
            }
        }
        Some(report(Sensor::Fmt, ran, findings))
    }

    /// A check-only formatter's list of files it would rewrite: `gofmt
    /// -l` prints one path per line, `ruff format --check` prints `Would
    /// reformat: <path>`.
    fn listed(&self, ran: &Ran, gofmt_list: bool) -> Vec<Finding> {
        ran.output
            .lines()
            .map(str::trim)
            .filter_map(|l| {
                l.strip_prefix("Would reformat: ")
                    .or_else(|| (gofmt_list && !l.is_empty() && !l.contains(' ')).then_some(l))
            })
            .map(|p| Finding {
                sensor: Sensor::Fmt,
                rule: "fmt".to_string(),
                file: Some(PathBuf::from(brief::rel(&self.workspace, Path::new(p)))),
                line: None,
                message: "not formatted".to_string(),
                hint: Some("run the formatter (the fmt command without --check)".to_string()),
            })
            .collect()
    }

    async fn check(
        &self,
        sensor: Sensor,
        argv: &[String],
        env: &[(String, std::ffi::OsString)],
        ctl: &Ctl<'_>,
    ) -> Option<SensorReport> {
        let ran = self.exec(argv, env, ctl).await;
        if ran.cancelled {
            return None;
        }
        let findings = match not_run(sensor, &ran) {
            Some(f) => vec![f],
            None => self.findings(sensor, &ran),
        };
        Some(report(sensor, ran, findings))
    }

    /// The narrowest test target: one run per distinct resolved argv,
    /// merged into one report. A run the budget no longer covers is
    /// recorded in `skipped`, never started.
    async fn test(
        &self,
        runs: &[Vec<String>],
        env: &[(String, std::ffi::OsString)],
        ctl: &Ctl<'_>,
        skipped: &mut Vec<String>,
    ) -> Option<SensorReport> {
        let mut all = Vec::new();
        let mut exit = Some(0);
        let mut duration = Duration::ZERO;
        let mut timed_out = false;
        let mut shown = Vec::new();
        for argv in runs {
            if !shown.is_empty() && ctl.spent() {
                skipped.push(parse::redacted(&self::shown(argv)));
                continue;
            }
            let ran = self.exec(argv, env, ctl).await;
            if ran.cancelled {
                return None;
            }
            duration += ran.duration;
            timed_out |= ran.timed_out;
            match not_run(Sensor::Test, &ran) {
                Some(f) => all.push(f),
                None => all.extend(self.findings(Sensor::Test, &ran)),
            }
            if ran.exit != Some(0) {
                exit = ran.exit;
            }
            shown.push(ran.command);
        }
        let mut r = SensorReport::capped(Sensor::Test, shown.join(" && "), all);
        r.exit = if timed_out { None } else { exit };
        r.duration = duration;
        r.timed_out = timed_out;
        Some(r)
    }

    /// The test argv for one edited file: placeholders resolved; a plain
    /// `cargo test` gets `-p <crate>`; a plain pytest gets the matching test
    /// file, else the file's package directory.
    fn narrow(&self, cmd: &str, file: &PathBuf) -> Result<Vec<String>, brief::BriefError> {
        let placeholders = cmd.contains("{crate}") || cmd.contains("{file}");
        let words = brief::resolve(cmd, &self.workspace, Some(file))?;
        if placeholders {
            return Ok(words);
        }
        let is = |i: usize, w: &str| words.get(i).is_some_and(|x| x == w);
        if is(0, "cargo")
            && is(1, "test")
            && !words
                .iter()
                .any(|w| w == "-p" || w == "--package" || w == "--workspace")
            && let Some(krate) = brief::crate_of(&self.workspace, file)
        {
            if !brief::valid_crate(&krate) {
                return Err(brief::BriefError {
                    line: 0,
                    text: krate,
                    reason: "crate name has characters outside [A-Za-z0-9_-]".to_string(),
                });
            }
            let mut out = vec![
                "cargo".to_string(),
                "test".to_string(),
                "-p".to_string(),
                krate,
            ];
            out.extend(words.iter().skip(2).cloned());
            return Ok(out);
        }
        let pytest = is(0, "pytest")
            || ((is(0, "python") || is(0, "python3")) && is(1, "-m") && is(2, "pytest"));
        let skip = if is(0, "pytest") { 1 } else { 3 };
        let has_target = words.iter().skip(skip).any(|w| !w.starts_with('-'));
        if pytest && !has_target && file.extension().is_some_and(|e| e == "py") {
            let mut out = words.clone();
            out.push("--".to_string());
            out.push(self.pytest_target(file));
            return Ok(out);
        }
        Ok(words)
    }

    fn pytest_target(&self, file: &Path) -> String {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("test_") || name.ends_with("_test.py") {
            return brief::rel(&self.workspace, file);
        }
        let test_name = format!("test_{name}");
        let dir = file.parent().unwrap_or(&self.workspace);
        let candidates = [
            dir.join(&test_name),
            dir.join("tests").join(&test_name),
            self.workspace.join("tests").join(&test_name),
        ];
        match candidates.iter().find(|c| c.is_file()) {
            Some(c) => brief::rel(&self.workspace, c),
            None => {
                let r = brief::rel(&self.workspace, dir);
                if r.is_empty() { ".".to_string() } else { r }
            }
        }
    }

    fn findings(&self, sensor: Sensor, ran: &Ran) -> Vec<Finding> {
        let mut f = parse::parse(sensor, &ran.command, &ran.output);
        if f.is_empty() && ran.exit != Some(0) {
            f.push(parse::unparsed(sensor, &ran.output));
        }
        for x in &mut f {
            if let Some(p) = &x.file
                && p.is_absolute()
            {
                x.file = Some(PathBuf::from(brief::rel(&self.workspace, p)));
            }
        }
        f
    }

    /// The structure rules and the never-touch globs, for the edited files.
    fn structure(&self, files: &[PathBuf]) -> SensorReport {
        let started = Instant::now();
        let mut out = Vec::new();
        for f in files {
            let rel = brief::rel(&self.workspace, f);
            let file = Some(PathBuf::from(&rel));
            if self.never_touch.iter().any(|g| g.is_match(&rel)) {
                out.push(Finding {
                    sensor: Sensor::Structure,
                    rule: "never-touch".to_string(),
                    file: file.clone(),
                    line: None,
                    message: "this path is on the brief's never-touch list".to_string(),
                    hint: Some("revert the change to this file".to_string()),
                });
            }
            let Ok(text) = std::fs::read_to_string(f) else {
                continue;
            };
            for rule in &self.structure {
                match rule {
                    StructureRule::MaxFileLines(max) => {
                        let n = text.lines().count();
                        if n > *max {
                            out.push(Finding {
                                sensor: Sensor::Structure,
                                rule: "max-file-lines".to_string(),
                                file: file.clone(),
                                line: None,
                                message: format!("{n} lines, the limit is {max}"),
                                hint: Some("split the file by responsibility".to_string()),
                            });
                        }
                    }
                    StructureRule::NoImport { from, to } => {
                        let krate = brief::crate_of(&self.workspace, f);
                        let inside = krate.as_deref() == Some(from.as_str())
                            || rel.split('/').any(|c| c == from);
                        if !inside {
                            continue;
                        }
                        if let Some(n) = import_line(&text, to) {
                            out.push(Finding {
                                sensor: Sensor::Structure,
                                rule: "no-import".to_string(),
                                file: file.clone(),
                                line: Some(n),
                                message: format!("{from} may not import {to}"),
                                hint: None,
                            });
                        }
                    }
                    StructureRule::Boundary { glob, name } => {
                        if !glob.compile_matcher().is_match(&rel) {
                            continue;
                        }
                        if let Some(n) = import_line(&text, name) {
                            out.push(Finding {
                                sensor: Sensor::Structure,
                                rule: "boundary".to_string(),
                                file: file.clone(),
                                line: Some(n),
                                message: format!("{} may not use {name}", glob.glob()),
                                hint: None,
                            });
                        }
                    }
                }
            }
        }
        let mut r = SensorReport::capped(Sensor::Structure, String::new(), out);
        r.duration = started.elapsed();
        r
    }

    /// Runs one argv in the workspace without a shell: a scrubbed
    /// environment, its own process group (killed whole on timeout or when
    /// the future is dropped), output captured with a bounded head and tail.
    async fn exec(
        &self,
        argv: &[String],
        env: &[(String, std::ffi::OsString)],
        ctl: &Ctl<'_>,
    ) -> Ran {
        let started = Instant::now();
        let command = brief::display(argv);
        let fail = |output: String, exit: Option<i32>| Ran {
            command: command.clone(),
            exit,
            output,
            duration: started.elapsed(),
            timed_out: false,
            not_started: true,
            cancelled: false,
            budget_cut: false,
        };
        let Some(program) = argv.first() else {
            return fail("empty command".to_string(), None);
        };
        let mut cmd = tokio::process::Command::new(program_path(program, &self.workspace));
        cmd.args(&argv[1..])
            .current_dir(&self.workspace)
            .env_clear()
            .envs(bash::sensor_env(&self.env_allow))
            .envs(env.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let spawned = {
            let _spawning = govrun_core::spawnlock::spawning();
            cmd.spawn()
        };
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return fail(format!("could not start `{program}`: {e}"), None),
        };
        let mut guard = TreeGuard {
            pid: child.id(),
            armed: true,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let r1 = child
            .stdout
            .take()
            .map(|s| bash::reader(s, false, tx.clone()));
        let r2 = child.stderr.take().map(|s| bash::reader(s, true, tx));
        let mut capture = bash::Capture::new(OUTPUT_HEAD, OUTPUT_TAIL);
        let own = tokio::time::Instant::now() + self.timeout;
        let (deadline, budget_cut) = match ctl.deadline {
            Some(b) if b < own => (b, true),
            _ => (own, false),
        };
        // The cancel token is polled on a 100 ms tick while the child runs.
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut cancelled = false;
        let status = loop {
            tokio::select! {
                Some((err, chunk)) = rx.recv() => capture.push(err, &chunk),
                st = child.wait() => break st.ok(),
                _ = tokio::time::sleep_until(deadline) => break None,
                _ = tick.tick() => {
                    if ctl.watch.cancelled() {
                        cancelled = true;
                        break None;
                    }
                }
            }
        };
        let timed_out = status.is_none() && !cancelled;
        if status.is_none() {
            kill_tree(guard.pid);
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        if !bash::drain(&mut rx, &mut capture).await {
            kill_tree(guard.pid);
            for r in [r1, r2].into_iter().flatten() {
                r.abort();
            }
            while let Ok((err, chunk)) = rx.try_recv() {
                capture.push(err, &chunk);
            }
        }
        guard.armed = false;
        Ran {
            command,
            exit: if status.is_none() {
                None
            } else {
                status.and_then(|s| s.code()).or(Some(-1))
            },
            output: capture.text(),
            duration: started.elapsed(),
            timed_out,
            not_started: false,
            cancelled,
            budget_cut: timed_out && budget_cut,
        }
    }
}

/// Head and tail of a command's output kept in memory.
const OUTPUT_HEAD: usize = 2 * 1024 * 1024;
const OUTPUT_TAIL: usize = 256 * 1024;

/// Kills the child's whole tree when dropped while armed.
struct TreeGuard {
    pid: Option<u32>,
    armed: bool,
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_tree(self.pid);
        }
    }
}

#[cfg(unix)]
fn kill_tree(pid: Option<u32>) {
    bash::kill_group(pid);
}

/// Windows: `taskkill /T /F` (by its full path) ends the child and every
/// descendant.
#[cfg(windows)]
fn kill_tree(pid: Option<u32>) {
    bash::kill_group(pid);
}

#[cfg(not(any(unix, windows)))]
fn kill_tree(_pid: Option<u32>) {}

/// The program to start. Unix: as written (PATH lookup by the OS).
/// Windows: a bare name is looked up on PATH with PATHEXT, so `npm` finds
/// `npm.cmd`.
#[cfg(not(windows))]
fn program_path(program: &str, _workspace: &Path) -> PathBuf {
    PathBuf::from(program)
}

#[cfg(windows)]
fn program_path(program: &str, workspace: &Path) -> PathBuf {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let path = std::env::var_os("PATH").unwrap_or_default();
    find_program(program, &path, &exts, workspace)
}

/// The Windows lookup of [`program_path`] over the given `PATH` and
/// `PATHEXT` values (compiled everywhere so it is tested everywhere). A
/// path or a name with an extension is used as written. PATH first, the
/// workspace last: a `cargo.cmd` the model wrote into the workspace never
/// shadows the real tool. Relative PATH entries (`.`, an empty entry) are
/// skipped, since they name the folder the process runs in, which may be
/// the workspace.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn find_program(
    program: &str,
    path: &std::ffi::OsStr,
    exts: &str,
    workspace: &Path,
) -> PathBuf {
    let p = Path::new(program);
    if p.extension().is_some() || p.components().count() > 1 {
        return p.to_path_buf();
    }
    let dirs = std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .chain(std::iter::once(workspace.to_path_buf()));
    for dir in dirs {
        for ext in exts.split(';').filter(|e| !e.is_empty()) {
            let c = dir.join(format!("{program}{ext}"));
            if c.is_file() {
                return c;
            }
        }
    }
    p.to_path_buf()
}

/// A command that did not really run (could not start, or the shell said
/// not executable / not found) is informational, never a finding to fix.
fn not_run(sensor: Sensor, ran: &Ran) -> Option<Finding> {
    if ran.timed_out {
        return Some(timeout_finding(sensor, ran));
    }
    if ran.not_started || matches!(ran.exit, Some(126 | 127)) {
        let first = ran
            .output
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("the command could not run");
        return Some(Finding {
            sensor,
            rule: "not-run".to_string(),
            file: None,
            line: None,
            message: parse::clip(&parse::redacted(first)),
            hint: Some("install the tool or fix the command in .govrun/brief.md".to_string()),
        });
    }
    None
}

/// A command the harness refused to build (bad crate name, bad quoting).
fn refused(sensor: Sensor, cmd: &str, e: &brief::BriefError) -> SensorReport {
    let f = Finding {
        sensor,
        rule: "not-run".to_string(),
        file: None,
        line: None,
        message: parse::clip(&parse::redacted(&format!("{}: `{}`", e.reason, e.text))),
        hint: Some("the command was not run".to_string()),
    };
    SensorReport::capped(sensor, parse::clip(cmd), vec![f])
}

fn failed(r: &SensorReport) -> bool {
    r.timed_out || r.exit.is_some_and(|e| e != 0)
}

fn report(sensor: Sensor, ran: Ran, findings: Vec<Finding>) -> SensorReport {
    let mut r = SensorReport::capped(sensor, ran.command, findings);
    r.exit = ran.exit;
    r.duration = ran.duration;
    r.timed_out = ran.timed_out;
    r
}

fn timeout_finding(sensor: Sensor, ran: &Ran) -> Finding {
    Finding {
        sensor,
        rule: "timeout".to_string(),
        file: None,
        line: None,
        message: parse::clip(&parse::redacted(&if ran.budget_cut {
            format!(
                "`{}` stopped at the sensor budget after {}s",
                ran.command,
                ran.duration.as_secs()
            )
        } else {
            format!(
                "`{}` did not finish in {}s",
                ran.command,
                ran.duration.as_secs()
            )
        })),
        hint: Some(if ran.budget_cut {
            "raise [sensors] budget_secs in .govrun/policy.toml or narrow the command".to_string()
        } else {
            "raise sensor-timeout in the brief or narrow the command".to_string()
        }),
    }
}

/// `--message-format json` for cargo clippy, check and build, right after
/// the subcommand (before any `--` that starts the tool's own flags).
pub fn with_json(mut argv: Vec<String>) -> Vec<String> {
    let cargo = argv.first().is_some_and(|w| w == "cargo")
        && argv
            .get(1)
            .is_some_and(|w| matches!(w.as_str(), "clippy" | "check" | "build"));
    let has = argv.iter().any(|w| w.starts_with("--message-format"));
    if cargo && !has {
        argv.insert(2, "--message-format".to_string());
        argv.insert(3, "json".to_string());
    }
    argv
}

static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:pub\s+)?(?:use|extern\s+crate|import|from)\s|require\(")
        .expect("import pattern")
});

/// The first line (1-based) that imports `name` (an import statement, or
/// a `name::` path in Rust code).
fn import_line(text: &str, name: &str) -> Option<u32> {
    let snake = name.replace('-', "_");
    let alt = format!("{}|{}", regex::escape(name), regex::escape(&snake));
    let word = Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9_\-])(?:{alt})(?:$|[^A-Za-z0-9_\-])"
    ))
    .ok()?;
    let path = Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9_])(?:{})::",
        regex::escape(&snake)
    ))
    .ok()?;
    text.lines()
        .position(|l| (IMPORT.is_match(l) && word.is_match(l)) || path.is_match(l))
        .map(|i| i as u32 + 1)
}

/// Per finding `<rule> · <file>:<line> · <message> · hint: <hint>`, grouped
/// by sensor, at most [`CORRECTION_CHARS`] characters.
pub fn correction(reports: &[SensorReport]) -> Option<String> {
    let total: u32 = reports.iter().map(SensorReport::total).sum();
    if total == 0 {
        return None;
    }
    let mut out = format!(
        "sensors after your edit: {total} finding{}. Fix them before going on.",
        if total == 1 { "" } else { "s" }
    );
    let mut shown = 0u32;
    let mut full = false;
    for r in reports.iter().filter(|r| r.total() > 0) {
        let head = format!("\n{}:", r.sensor.word());
        if out.chars().count() + head.len() > CORRECTION_CHARS - 24 {
            break;
        }
        out.push_str(&head);
        for f in &r.findings {
            let line = format!("\n- {}", f.line());
            if out.chars().count() + line.chars().count() > CORRECTION_CHARS - 24 {
                full = true;
                break;
            }
            out.push_str(&line);
            shown += 1;
        }
        if full {
            break;
        }
    }
    if total > shown {
        out.push_str(&format!("\n(and {} more)", total - shown));
    }
    Some(parse::redacted(&out))
}

#[cfg(test)]
mod path_tests {
    use super::find_program;

    /// A relative PATH entry names the folder the process runs in (for
    /// tests, the crate folder, which holds `Cargo.toml`): it is skipped,
    /// so a program planted there is never found ahead of the real one.
    #[test]
    fn relative_path_entries_are_skipped_and_the_workspace_stays_last() {
        let ws = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        // `.` alone: `./Cargo.toml` exists but is not found.
        let dot = std::ffi::OsString::from(".");
        let found = find_program("Cargo", &dot, ".toml", ws.path());
        assert_eq!(found, std::path::PathBuf::from("Cargo"));
        if !cfg!(unix) {
            return;
        }
        // A relative entry naming the workspace, ahead of a real folder:
        // the real folder wins.
        std::fs::write(ws.path().join("tool.cmd"), "planted").unwrap();
        std::fs::write(real.path().join("tool.cmd"), "real").unwrap();
        let cwd = std::env::current_dir().unwrap();
        let up = "../".repeat(cwd.components().count().saturating_sub(1));
        let rel_ws = format!(
            "{up}{}",
            ws.path().strip_prefix("/").unwrap_or(ws.path()).display()
        );
        assert!(std::path::Path::new(&rel_ws).join("tool.cmd").is_file());
        let path =
            std::env::join_paths([std::path::PathBuf::from(&rel_ws), real.path().into()]).unwrap();
        assert_eq!(
            find_program("tool", &path, ".cmd", ws.path()),
            real.path().join("tool.cmd")
        );
        // With nothing on PATH the workspace is still the last resort.
        let none = std::ffi::OsString::new();
        assert_eq!(
            find_program("tool", &none, ".cmd", ws.path()),
            ws.path().join("tool.cmd")
        );
    }
}
