mod attach;
mod bench;
mod doctor;
mod ext_cli;
mod report;
mod voice_cli;

use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::{Duration, Instant};

use clap::{CommandFactory, Parser, Subcommand};
use uuid::Uuid;

use govrun_app::{AppClient, AppLink, Connection};
use govrun_audit::LocalAudit;
use govrun_core::{Config, EngineId, Event, EventKind, VerdictKind};
use govrun_engines::{Detected, LaunchRequest, NoVerdicts, VerdictSource, relay::HookInput};
use govrun_mascot::{Animator, Mood};
use govrun_observer::Observer;
/// `println!` that never panics: when stdout is closed or broken (the
/// reader went away, the terminal hung up), the line is dropped quietly.
macro_rules! outln {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

/// `eprintln!` that never panics (see [`outln`]).
macro_rules! errln {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

use govrun_tui::{Status, color_enabled, render_flags, render_status, render_welcome};

use report::render_finished;

/// Shown by `doctor`: what govrun keeps from a launched engine's own config
/// writes between launches.
const ENGINE_CONFIG_NOTE: &str = "note: settings a launched engine saves into its own config during a govrun session (model choice, added MCP servers, Gemini /settings) are not carried into the next launch; only Codex hook and directory trust is kept";

/// How long startup work may take before the working indicator appears.
const INDICATOR_DELAY: Duration = Duration::from_millis(150);

/// How long a relay process waits for queued app posts before exiting when
/// a permission decision is pending (`PreToolUse`).
const RELAY_FLUSH_DECISION: Duration = Duration::from_millis(400);

/// How long a relay process waits for queued app posts for other events.
const RELAY_FLUSH: Duration = Duration::from_millis(100);

/// How long the launcher waits for queued app posts before exiting.
const RUN_FLUSH: Duration = Duration::from_secs(2);

/// The harness's usage line, first in `--help`.
const USAGE: &str = govrun_tui::brand::USAGE;

/// `--help`: the tagline, the harness's usage, the two ways in (one line
/// each: the harness, and the launcher), its options, then the commands;
/// `more:` last.
const HELP_TEMPLATE: &str = "{about-with-newline}\n{usage-heading} {usage}\n\n  govrun          the harness: /launcher adds a session beside it\n  govrun launch   the launcher: sessions and engines, with the governance column\n\nArguments:\n{positionals}\n\nOptions:\n{options}\n\nCommands:\n{subcommands}\n{after-help}";

/// `launch`'s line under `more:` in `--help`. The other engines' switch
/// is named by `govrun config`, not here.
const LAUNCH_LINE: &str = govrun_tui::LAUNCH_HELP;

/// `govrun launch --engine <E>` for an engine other than govrun while the
/// other engines are off.
fn engine_off_line(engine: EngineId) -> String {
    format!(
        "engine {} is off · enable other engines with: govrun config launcher on",
        engine.as_str()
    )
}

/// `--help`'s first line: [`govrun_tui::TAGLINE`] with its first letter
/// capitalised, since it opens the page.
const HELP_ABOUT: &str = "Every tool call governed, live. Every decision in a local audit. Runs offline with a local model.";

#[derive(Parser)]
#[command(
    name = "govrun",
    version,
    about = HELP_ABOUT,
    override_usage = USAGE,
    help_template = HELP_TEMPLATE
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// The model (default: the `[model]` choice in .govrun/policy.toml,
    /// else claude-sonnet-5). `/model` switches it in the session.
    #[arg(long)]
    model: Option<String>,

    /// Reasoning effort for this run: low, medium, high or max (default:
    /// `[model] effort` in .govrun/policy.toml, else the provider's own).
    /// `/effort` changes it in the session.
    #[arg(long, value_name = "LEVEL")]
    effort: Option<String>,

    /// Stop denied tool calls and pause asked ones until you answer
    /// (default: observe and record; the safety floor applies either way).
    #[arg(long, global = true)]
    enforce: bool,

    /// Auto-approve for this run, over `[gate] auto_approve` in
    /// .govrun/policy.toml and the user's config: asks are answered yes
    /// and recorded as `auto`; denies, the safety floor, rm -rf, force
    /// push and publish are unchanged (auto-approve is on by default).
    #[arg(long, global = true, visible_alias = "auto-approve")]
    auto: bool,

    /// Auto-approve off for this run: every ask waits for your answer
    /// (beats --auto and every config).
    #[arg(long, global = true)]
    manual: bool,

    /// Continue an earlier session: its id or a unique prefix.
    #[arg(long, value_name = "SESSION")]
    resume: Option<String>,

    /// A name for the session, shown in `govrun agents` (default: the
    /// first words of the prompt, or the directory name).
    #[arg(long, value_name = "TEXT")]
    name: Option<String>,

    /// The harness alone, full screen: what plain `govrun` opens now
    /// (kept for scripts that pass it).
    #[arg(long, hide = true)]
    plain: bool,

    /// Start without the lessons from past sessions in this repo, for
    /// this run (`GOVRUN_NO_LESSONS=1` does the same for scripts).
    #[arg(long, global = true)]
    no_lessons: bool,

    /// When a provider's usage limit stops a model call, wait for it to
    /// reset and go on (`true`), or fail the turn (`false`). Default:
    /// `[limits] resume_on_reset` in the user config, else true.
    #[arg(long, global = true, value_name = "bool")]
    resume_on_reset: Option<bool>,

    /// The first message, after `--`.
    prompt: Vec<String>,
}

/// `govrun launch`'s arguments: the optional launcher for other
/// harnesses.
#[derive(clap::Args, Debug, Clone, Default)]
struct LaunchArgs {
    /// The model to run, e.g. claude, gpt-4, gemini-2.0.
    #[arg(long)]
    model: Option<String>,

    /// The engine, in the form's order: govrun (the native harness),
    /// claude-code, codex, gemini, opencode, or auto (the default: picked
    /// from the model).
    #[arg(long)]
    engine: Option<String>,

    /// Run the harness in its non-interactive print mode.
    #[arg(long, hide = true)]
    non_interactive: bool,

    /// Hand the terminal straight to the engine instead of opening the
    /// full-screen view.
    #[arg(long)]
    plain: bool,

    /// A name for the agent, shown in the view and in `govrun agents`
    /// (default: the first words of the prompt, or the directory name).
    #[arg(long, value_name = "TEXT")]
    name: Option<String>,

    /// Open on the new-agent form instead of starting the harness (for
    /// scripts and tests; `GOVRUN_NO_AUTO=1` does the same).
    #[arg(long)]
    no_auto: bool,

    /// The prompt to run.
    prompt: Vec<String>,

    /// `--enforce`, copied from the global flag.
    #[arg(skip)]
    enforce: bool,

    /// `--auto`, copied from the global flag.
    #[arg(skip)]
    auto: bool,

    /// `--manual`, copied from the global flag.
    #[arg(skip)]
    manual: bool,
}

/// `govrun audit ...`.
#[derive(Subcommand)]
enum AuditCmd {
    /// Walk an agent's audit hash chain (or every agent's with --all):
    /// names the first row edited, removed or cut off without the rows
    /// after it being recomputed.
    Verify {
        /// A full agent id, or 8 or more of its first hex characters.
        #[arg(
            value_name = "AGENT",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        task: Option<String>,
        /// Every agent in the audit folder.
        #[arg(long)]
        all: bool,
        /// A head noted earlier (from the receipt, 32 or more hex): passes
        /// when it is the hash of a row of this agent's chain, and says
        /// which, even after the agent wrote more rows.
        #[arg(long, value_name = "HEX", conflicts_with = "all")]
        head: Option<String>,
    },
}

/// `govrun prices ...`.
#[derive(Subcommand)]
enum PricesCmd {
    /// Read the published price file and list what differs from the
    /// prices in use; on a terminal, asks which changes to apply.
    Check {
        /// Only these providers (`openai`, `bedrock`, ...); all when none.
        #[arg(value_name = "PROVIDER")]
        providers: Vec<String>,
        /// Apply without asking (a change above 5x is never applied this
        /// way).
        #[arg(long)]
        apply: bool,
    },
    /// Put the previous price file back, or drop it for the built-in
    /// prices.
    Reset,
    /// Where the prices in use come from and when they were read.
    Show,
}

#[derive(Subcommand)]
enum Command {
    /// Write .govrun/ in this directory: a brief, the policy, memory.
    Init {
        /// Replace an existing brief with the detected template.
        #[arg(long)]
        force: bool,
    },
    /// List the models the harness knows, with their windows, the
    /// providers' prices and where each price was read.
    Models {
        /// Print the catalog as JSON, for scripts and docs.
        #[arg(long)]
        json: bool,
        /// Ask Amazon Bedrock which models this account lists, per vendor,
        /// with their availability and the catalog rows that call them
        /// (read-only calls signed with your AWS credentials).
        #[arg(long, conflicts_with = "json")]
        live: bool,
    },
    /// Report GovRun's health: version, config, app connection, models.
    Doctor {
        /// Also remove stale session sockets (left by a harness that
        /// ended without removing its own).
        #[arg(long)]
        fix: bool,
    },
    /// List recorded agents, newest first.
    #[command(alias = "tasks")]
    Agents {
        /// Show at most this many agents.
        #[arg(short = 'n', long = "limit", default_value_t = 20)]
        limit: usize,
    },
    /// Show the flags raised during an agent's run.
    Flags {
        /// The agent's name, or its id as printed when the agent finished
        /// (8 or more of its first hex characters).
        #[arg(value_name = "AGENT")]
        task: String,
    },
    /// Show the end-of-run summary for an agent, or with --month what
    /// this machine's sessions saved this month.
    Summary {
        /// The agent's name, or its id as printed when the agent finished
        /// (8 or more of its first hex characters).
        #[arg(value_name = "AGENT", required_unless_present = "month")]
        task: Option<String>,
        /// What every session on this machine saved this month, by source.
        #[arg(long, conflicts_with = "task")]
        month: bool,
    },
    /// Print a session's receipt: what it did, decided, cost, saved and
    /// learned, from its records.
    Receipt {
        /// `last` (the newest session here), or 4 or more characters of
        /// the session's id.
        #[arg(value_name = "SESSION")]
        session: String,
    },
    /// Check an agent's audit: `verify` walks its hash chain.
    #[command(subcommand)]
    Audit(AuditCmd),
    /// Model prices: compare them with the price file GovRun publishes and
    /// apply the changes you accept (check, reset, show).
    #[command(subcommand)]
    Prices(PricesCmd),
    /// Attach this terminal to a running govrun as another screen (Ctrl-\
    /// detaches; the agent keeps running). Without an argument, lists them.
    Attach {
        /// The session's number in the list, or 4 or more characters of
        /// its id.
        #[arg(value_name = "SESSION")]
        target: Option<String>,
    },
    /// Hooks: programs run around tool calls (add, list, remove, test,
    /// approve).
    #[command(subcommand)]
    Hook(ext_cli::HookCmd),
    /// MCP servers over stdio: their tools pass the gate (add, list,
    /// remove, test, approve).
    #[command(subcommand)]
    Mcp(ext_cli::McpCmd),
    /// Voice input for /voice: OpenAI's Whisper base.en, run on this
    /// machine (install, remove, status).
    #[command(subcommand)]
    Voice(voice_cli::VoiceCmd),
    /// Show GovRun's settings, or change one: `govrun config <key> <value>`.
    Config {
        /// The setting.
        key: Option<String>,
        /// Its new value.
        value: Option<String>,
    },
    /// The launcher, directly: its new-agent form. The other engines
    /// (claude-code, codex, gemini, opencode) are off by default; `govrun
    /// config` names the switch. --help lists it under `more:`.
    #[command(hide = true)]
    Launch(LaunchArgs),
    /// The harness, by its earlier name (also used inside launcher tiles).
    #[command(hide = true)]
    Harness {
        /// The model (default: claude-sonnet-5).
        #[arg(long)]
        model: Option<String>,
        /// Reasoning effort for this run: low, medium, high or max.
        #[arg(long, value_name = "LEVEL")]
        effort: Option<String>,
        /// Continue an earlier session: its id or a unique prefix.
        #[arg(long, value_name = "SESSION")]
        resume: Option<String>,
        /// The workspace (default: the current directory).
        #[arg(long, value_name = "DIR")]
        cwd: Option<std::path::PathBuf>,
        /// Run inside a launcher tile (set by the launcher).
        #[arg(long, hide = true, requires = "task")]
        child: bool,
        /// The launcher's task id.
        #[arg(long, hide = true)]
        task: Option<String>,
        /// The agent's name.
        #[arg(long, value_name = "TEXT")]
        name: Option<String>,
        /// The first message, after `--`.
        prompt: Vec<String>,
    },
    /// List launched engines detected on PATH (launcher).
    #[command(hide = true)]
    Engines,
    /// Run tasks unattended: `--queue <file>` runs its lines (one task per
    /// line, `#` comments) one after the other in one session, then
    /// prints the receipt. Without `--queue`: a team's separate-session
    /// child (one task after `--`, only the answer printed).
    Run {
        /// A file of tasks, one per line; `#` starts a comment.
        #[arg(
            long,
            value_name = "file",
            conflicts_with_all = ["task", "parent", "mode", "perm", "limit_wait_max", "prompt"]
        )]
        queue: Option<std::path::PathBuf>,
        /// The child's task id (the team's member id).
        #[arg(long, value_name = "ID", hide = true)]
        task: Option<String>,
        /// The parent's task id.
        #[arg(long, value_name = "ID", hide = true)]
        parent: Option<String>,
        /// The model (default: the parent's choice).
        #[arg(long)]
        model: Option<String>,
        /// The parent's gate mode, `observe` or `enforce`: the child is
        /// never less strict.
        #[arg(long, value_name = "MODE", hide = true)]
        mode: Option<String>,
        /// The parent session's tightening settings, `<tool>=ask|deny`
        /// (repeatable; `allow` is refused).
        #[arg(long = "perm", value_name = "tool=ask|deny", hide = true)]
        perm: Vec<String>,
        /// The parent's limit-wait cap in seconds: a child never waits
        /// longer.
        #[arg(long, value_name = "secs", hide = true)]
        limit_wait_max: Option<u64>,
        /// The task, after `--`.
        #[arg(hide = true)]
        prompt: Vec<String>,
    },
    /// Print each key event this terminal sends (Esc twice quits).
    #[command(hide = true)]
    Keys,
    /// Play the mascot animation.
    #[command(hide = true)]
    Mascot {
        #[arg(long, default_value_t = 8)]
        seconds: u64,
    },
    /// Token benchmark: the bench/ tasks with the context features off and
    /// on (a developer tool; calls the model with your key).
    #[command(hide = true)]
    Bench {
        /// Only these tasks (comma-separated names).
        #[arg(long)]
        tasks: Option<String>,
        /// The model (default: claude-sonnet-5).
        #[arg(long)]
        model: Option<String>,
        /// baseline, ledger and/or full, comma-separated (default: all).
        #[arg(long)]
        config: Option<String>,
        /// Runs per task and configuration.
        #[arg(long, default_value_t = 1)]
        runs: u32,
        /// Results file (default: bench/results/<date>.json; the .md is
        /// written next to it).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// The bench folder (default: ./bench).
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// Stop the whole run at this spend, in dollars: the task running
        /// then ends as `budget`, the rest are skipped, the report is
        /// still written.
        #[arg(long, value_name = "USD")]
        max_cost: Option<f64>,
        /// Stop the whole run at this many provider requests, the same way.
        #[arg(long, value_name = "N")]
        max_calls: Option<u32>,
        /// Print the task and configuration matrix with the worst-case
        /// call count, and exit without calling a model.
        #[arg(long)]
        plan: bool,
        /// off (default): every run fresh; on: a task's runs share their
        /// history, so each starts with the earlier runs' lessons; both:
        /// the matrix once each way, compared in the report.
        #[arg(long, value_name = "off|on|both", default_value = "off")]
        lessons: String,
        /// The arm every attempt runs: plain (repair off), repaired,
        /// lessons, test-first, read-plan-edit or direct. The last three
        /// are loop orders the harness enforces; docs/bench.md lists them.
        #[arg(long, value_name = "ARM", default_value = "plain")]
        approach: String,
        /// Run a task again, fresh, up to N times while its check fails
        /// (0 to 10; the same --max-cost cap).
        #[arg(long, value_name = "N", default_value_t = 0)]
        retry: u32,
    },
    /// What past sessions in this repo cost and what would cut it, offline;
    /// `--record` prints the learning record (rows, pass counts by model
    /// and approach, ratings, the last 5 rows).
    Learn {
        /// Print the learning record only.
        #[arg(long)]
        record: bool,
        /// How far back to read: 30d, 12h, 2w (default 30d).
        #[arg(long, value_name = "WINDOW")]
        since: Option<String>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List what past sessions in this repo taught: blocked, failed,
    /// refused and stopped calls, with their records. Offline.
    Lessons {
        /// How far back to read: 30d, 12h, 2w (default 30d).
        #[arg(long, value_name = "WINDOW")]
        since: Option<String>,
        /// Print the lessons as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Called by a launched harness's hooks; reads one hook call on stdin.
    #[command(hide = true)]
    HookRelay {
        #[arg(long)]
        engine: Option<String>,
        #[arg(long)]
        task: Option<String>,
    },
}

/// The `more:` section at the end of `--help`: `launch`.
fn more_help() -> String {
    format!("more:\n  launch   {LAUNCH_LINE}")
}

/// The command line's definition, `launch` listed under `more:`.
fn cli_command() -> clap::Command {
    Cli::command().after_help(more_help())
}

/// What a command line without a subcommand does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Default_ {
    /// The governed harness alone, full screen, at every size (`--plain`
    /// is the same). It grows into the launcher in place (`n n`,
    /// `/launcher`) when a second session is added.
    Harness,
    /// No terminal and no prompt: print `--help`.
    Help,
    /// A prompt but no terminal: the harness needs one.
    NeedsTerminal,
}

/// Dispatch for `govrun [--model M] [-- prompt]`: the harness on a
/// terminal; without one, `--help`, or an error when a prompt was given.
fn default_action(cli: &Cli, tty: bool) -> Default_ {
    if tty {
        Default_::Harness
    } else if cli.prompt.is_empty() && cli.resume.is_none() {
        Default_::Help
    } else {
        Default_::NeedsTerminal
    }
}

/// `govrun launch` with the other engines off (`others` false): an
/// engine other than govrun is refused with [`engine_off_line`]
/// (`Err(line)`), and a run with no engine or `auto` goes to govrun. On,
/// nothing changes.
fn engine_gate(args: &mut LaunchArgs, others: bool) -> Result<(), String> {
    if others {
        return Ok(());
    }
    let auto = args
        .engine
        .as_deref()
        .is_none_or(|e| e.eq_ignore_ascii_case("auto"));
    if auto {
        // Something to run: the native harness, the one engine on; else
        // the form, which offers it alone.
        args.engine = (args.model.is_some() || !args.prompt.is_empty())
            .then(|| EngineId::Native.as_str().to_string());
        return Ok(());
    }
    match args.engine.as_deref().map(EngineId::from_str) {
        Some(Ok(id)) if id != EngineId::Native => Err(engine_off_line(id)),
        // govrun itself, or a word that is no engine (refused further on).
        _ => Ok(()),
    }
}

/// True for exactly `govrun help` or `govrun /help`: the first screen, not
/// clap's own help (`govrun help <command>` still goes to clap).
fn is_first_screen_help(args: &[String]) -> bool {
    args.len() == 2 && matches!(args[1].as_str(), "help" | "/help")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if is_first_screen_help(&args) {
        // Plain text, the full clauses: no colour, no terminal needed.
        for l in govrun_native::help_screen::first_screen(100, false) {
            outln!("{l}");
        }
        return ExitCode::SUCCESS;
    }
    // macOS starts with 256 open files: raise the soft limit so sockets,
    // pipes and the audit never run the harness out of descriptors.
    let _ = govrun_core::fdlimit::raise_nofile();
    // `[ui] theme`: every screen of this process draws one palette.
    govrun_tui::theme::set_light(govrun_core::config::light_theme());
    let launcher_env = std::env::var("GOVRUN_LAUNCHER").ok();
    let config_text = read_config_text();
    let launcher = launcher_enabled(launcher_env.as_deref(), &config_text);
    let open = launcher_open(launcher_env.as_deref(), &config_text);
    let parsed = cli_command()
        .try_get_matches()
        .and_then(|m| <Cli as clap::FromArgMatches>::from_arg_matches(&m));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(e) => {
            // A harness treats some non-zero hook exits as a block, so the
            // relay fails open even on argument errors.
            if std::env::args().nth(1).as_deref() == Some("hook-relay") {
                log_relay_error(&format!("argument error: {e}"));
                return ExitCode::SUCCESS;
            }
            e.exit();
        }
    };

    if cli.enforce && !enforce_applies(&cli) {
        errln!("{ENFORCE_NATIVE_ONLY}");
    }
    if cli.no_lessons {
        // Process state, not the environment: it never reaches a shell
        // command or a launched engine. The launcher passes
        // `--no-lessons` on to the harness tiles it starts.
        govrun_core::switches::set_no_lessons();
    }

    match cli.command {
        Some(Command::Harness {
            model,
            effort,
            resume,
            cwd,
            child,
            task,
            name,
            prompt,
        }) => cmd_harness(HarnessCli {
            model,
            effort,
            resume,
            cwd,
            child,
            task,
            name,
            prompt,
            enforce: cli.enforce,
            auto: cli.auto,
            manual: cli.manual,
            opening_note: None,
            grow: false,
            resume_on_reset: cli.resume_on_reset,
        }),
        Some(Command::Launch(mut args)) => {
            // Off (the default): the harness alone; nothing else runs.
            if !open {
                outln!("{}", govrun_core::config::LAUNCHER_OFF_LINE);
                return ExitCode::from(2);
            }
            if let Err(line) = engine_gate(&mut args, launcher) {
                outln!("{line}");
                return ExitCode::from(2);
            }
            args.enforce = cli.enforce;
            args.auto = cli.auto;
            args.manual = cli.manual;
            cmd_launch(args, launcher)
        }
        Some(Command::Attach { target }) => cmd_attach(target.as_deref()),
        Some(Command::Audit(AuditCmd::Verify { task, all, head })) => {
            cmd_audit_verify(task.as_deref(), all, head.as_deref())
        }
        // A change from a session only on the user's `y`; reading is free.
        Some(Command::Config { value: Some(_), .. })
            if let Some(code) =
                ext_cli::refuse_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER)) =>
        {
            code
        }
        Some(Command::Config { key, value }) => cmd_config(key.as_deref(), value.as_deref()),
        // A change from a session only on the user's `y`, as for config.
        Some(Command::Prices(PricesCmd::Check { apply: true, .. } | PricesCmd::Reset))
            if let Some(code) =
                ext_cli::refuse_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER)) =>
        {
            code
        }
        Some(Command::Prices(cmd)) => cmd_prices(cmd),
        Some(Command::Hook(c)) => ext_cli::cmd_hook(c),
        Some(Command::Mcp(c)) => ext_cli::cmd_mcp(c),
        Some(Command::Voice(c)) => voice_cli::cmd_voice(c),
        Some(Command::Models { live: true, .. }) => match govrun_native::wiring::bedrock_live() {
            Ok(lines) => {
                for l in lines {
                    outln!("{l}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("govrun models --live: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Models { json, .. }) => {
            if json {
                outln!("{}", models_json(&models_catalog()));
            } else {
                for l in models_lines() {
                    outln!("{l}");
                }
            }
            ExitCode::SUCCESS
        }
        // From a session only on the user's `y` (the session marker).
        Some(Command::Init { .. })
            if let Some(code) =
                ext_cli::refuse_in_session(std::env::var_os(govrun_core::ext::SESSION_MARKER)) =>
        {
            code
        }
        Some(Command::Init { force }) => match std::env::current_dir() {
            Ok(dir) => match init_in(&dir) {
                Ok(lines) => {
                    for l in &lines {
                        outln!("{l}");
                    }
                    // The stack's brief template, then the coverage line.
                    match govrun_agent::sense::templates::after_init(
                        &dir,
                        &lines,
                        force,
                        govrun_tui::PRODUCT,
                    ) {
                        Ok(more) => init_report(&dir, more).iter().for_each(|l| outln!("{l}")),
                        Err(e) => {
                            errln!("error: brief template: {e}");
                            return ExitCode::from(2);
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    errln!("error: {e}");
                    ExitCode::from(2)
                }
            },
            Err(e) => {
                errln!("error: could not read the current directory: {e}");
                ExitCode::from(2)
            }
        },
        Some(Command::Engines) => {
            cmd_engines(launcher);
            ExitCode::SUCCESS
        }
        Some(Command::Doctor { fix }) => {
            cmd_doctor(launcher, fix);
            ExitCode::SUCCESS
        }
        Some(Command::Agents { limit }) => {
            let code = cmd_agents(limit);
            if let Ok(cwd) = std::env::current_dir() {
                for l in member_lines(&cwd) {
                    outln!("{l}");
                }
            }
            code
        }
        Some(Command::Flags { task }) => cmd_task_view(&task, false),
        Some(Command::Receipt { session }) => cmd_receipt(&session),
        Some(Command::Summary { month: true, .. }) => cmd_month_summary(),
        Some(Command::Summary { task, .. }) => {
            cmd_task_view(task.as_deref().unwrap_or_default(), true)
        }
        Some(Command::Run {
            queue: Some(file),
            model,
            ..
        }) => cmd_queue(
            &file,
            model,
            cli.enforce,
            (cli.auto, cli.manual),
            cli.resume_on_reset,
        ),
        Some(Command::Run {
            task,
            parent,
            model,
            mode,
            perm,
            prompt,
            limit_wait_max,
            queue: None,
        }) => cmd_child(
            ChildCli {
                task,
                parent,
                model,
                mode,
                perm,
                prompt,
            },
            child_parent_limit(cli.resume_on_reset, limit_wait_max),
        ),
        Some(Command::Keys) => match govrun_native::term::print_keys() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                errln!("error: {e}");
                ExitCode::from(2)
            }
        },
        Some(Command::Mascot { seconds }) => {
            govrun_mascot::play_demo(seconds);
            ExitCode::SUCCESS
        }
        Some(Command::Bench {
            tasks,
            model,
            config,
            runs,
            out,
            dir,
            max_cost,
            max_calls,
            plan,
            lessons,
            approach,
            retry,
        }) => match bench::LessonsMode::parse(&lessons).and_then(|lessons| {
            let approach = govrun_agent::approach::Approach::parse(&approach)?;
            bench::cmd_bench(bench::BenchArgs {
                tasks,
                model,
                config,
                runs,
                out,
                dir,
                max_cost,
                max_calls,
                plan,
                lessons,
                approach,
                retry,
            })
        }) {
            Ok(lines) => {
                for l in lines {
                    outln!("{l}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                errln!("error: {e}");
                ExitCode::from(2)
            }
        },
        Some(Command::Learn {
            record,
            since,
            json,
        }) => {
            let mut args: Vec<String> = Vec::new();
            if record {
                args.push("--record".to_string());
            }
            if let Some(s) = since {
                args.extend(["--since".to_string(), s]);
            }
            if json {
                args.push("--json".to_string());
            }
            match std::env::current_dir() {
                Ok(dir) => match govrun_learn::cli::cli(&args, &dir) {
                    0 => ExitCode::SUCCESS,
                    c => ExitCode::from(u8::try_from(c).unwrap_or(1)),
                },
                Err(e) => {
                    errln!("error: could not read the current directory: {e}");
                    ExitCode::from(2)
                }
            }
        }
        Some(Command::Lessons { since, json }) => {
            let mut args: Vec<String> = Vec::new();
            if let Some(s) = since {
                args.extend(["--since".to_string(), s]);
            }
            if json {
                args.push("--json".to_string());
            }
            match std::env::current_dir() {
                Ok(dir) => match govrun_learn::lessons::cli(&args, &dir) {
                    0 => ExitCode::SUCCESS,
                    c => ExitCode::from(u8::try_from(c).unwrap_or(1)),
                },
                Err(e) => {
                    errln!("error: could not read the current directory: {e}");
                    ExitCode::from(2)
                }
            }
        }
        Some(Command::HookRelay { engine, task }) => {
            if let Err(e) = cmd_hook_relay(engine.as_deref(), task.as_deref()) {
                log_relay_error(&e);
            }
            // Fail open: a relay problem must never break the harness.
            ExitCode::SUCCESS
        }
        None => {
            // A bad level is refused before anything else, terminal or not.
            if let Err(code) = effort_arg(cli.effort.as_deref()) {
                return ExitCode::from(code);
            }
            let tty = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
            match default_action(&cli, tty) {
                Default_::Harness => {
                    // The harness alone never inherits a launcher switch
                    // from the shell (the hosted flags, auto-approve, a
                    // grow ticket): only a launcher sets them, for a tile
                    // it starts itself.
                    scrub_launcher_switches();
                    cmd_harness(HarnessCli {
                        model: cli.model,
                        effort: cli.effort,
                        resume: cli.resume,
                        cwd: None,
                        child: false,
                        task: None,
                        name: cli.name,
                        prompt: cli.prompt,
                        enforce: cli.enforce,
                        auto: cli.auto,
                        manual: cli.manual,
                        opening_note: None,
                        grow: true,
                        resume_on_reset: cli.resume_on_reset,
                    })
                }
                Default_::Help => {
                    let _ = cli_command().print_help();
                    outln!();
                    ExitCode::SUCCESS
                }
                Default_::NeedsTerminal => {
                    errln!("error: govrun needs a terminal");
                    ExitCode::from(2)
                }
            }
        }
    }
}

/// `govrun attach [SESSION]`: lists the running sessions, or attaches
/// this terminal to one as another screen.
fn cmd_attach(target: Option<&str>) -> ExitCode {
    // The tile of the launcher a harness grew into: the session's first
    // screen (the harness admits it as such only as that launcher's own,
    // after the launcher vouched), so Ctrl-C goes to the session.
    let first = std::env::var(govrun_engines::screens::FIRST_SCREEN_ENV).as_deref() == Ok("1");
    scrub_env(govrun_engines::screens::FIRST_SCREEN_ENV);
    let Some(dir) = govrun_engines::screens::socket_dir() else {
        errln!("error: no folder for session sockets");
        return ExitCode::from(2);
    };
    let audit = open_audit_in_force().ok();
    let sessions = attach::live_sessions(&dir, audit.as_ref());
    let Some(target) = target else {
        let count =
            |id: Uuid| govrun_engines::screens::query_screens(&dir, id).map_or(1, |s| s.len());
        for l in attach::list_lines(&sessions, &count) {
            outln!("{l}");
        }
        return ExitCode::SUCCESS;
    };
    let session = match attach::resolve(target, &sessions) {
        Ok(s) => s.clone(),
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    if !(std::io::stdout().is_terminal() && std::io::stdin().is_terminal()) {
        errln!("error: govrun attach needs a terminal");
        return ExitCode::from(2);
    }
    // Not from inside a workspace: a harness refuses a screen working in
    // its own (where the agent's tools run).
    let _ = std::env::set_current_dir(&dir);
    let stream = match govrun_engines::screens::connect(&dir, session.id) {
        Ok(s) => s,
        Err(e) => {
            errln!("error: session {} did not answer: {e}", session.short());
            return ExitCode::from(2);
        }
    };
    match govrun_native::screens::attach_as(stream, first) {
        Ok(govrun_native::screens::AttachEnd::Detached) => {
            outln!(
                "detached from {} ({}) · it keeps running · govrun attach {} comes back",
                session.name,
                session.short(),
                session.short()
            );
            ExitCode::SUCCESS
        }
        Ok(govrun_native::screens::AttachEnd::Ended) => {
            outln!(
                "{} ({}) · session ended · govrun attach lists the live ones",
                session.name,
                session.short()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            errln!("error: attach: {e}");
            ExitCode::from(2)
        }
    }
}

/// `govrun launch`: the launcher's full-screen view, or its plain path.
/// `others`: the other engines are on.
fn cmd_launch(args: LaunchArgs, others: bool) -> ExitCode {
    // Started by a harness growing in its own terminal: read once, then
    // gone from this process (the token reaches the session's tile alone).
    let grown = govrun_view::Adopt::from_env(|k| std::env::var(k).ok());
    // Auto-approve and the hosted flags reach a harness only as this
    // launcher's own extras.
    scrub_launcher_switches();
    if let Some(adopt) = grown {
        return cmd_grown(&args, adopt, others);
    }
    if view_eligible(&args)
        && let Some(code) = cmd_view(&args, others)
    {
        return code;
    }
    if args.prompt.is_empty() {
        if let Some(note) = launch_too_small(&args) {
            errln!("{note}");
            return ExitCode::from(2);
        }
        let mut cmd = cli_command();
        if let Some(launch) = cmd.find_subcommand_mut("launch") {
            let _ = launch.print_help();
        }
        outln!();
        return ExitCode::SUCCESS;
    }
    cmd_run(args, others)
}

/// The launcher a harness grew into, on the terminal the harness let go
/// of: the harness's running session is its first tile ([`govrun_view::
/// run_grown`]). Started by the harness itself (see [`grow_launcher`]),
/// never by hand. On any failure it says why and ends; the harness then
/// takes its terminal back.
fn cmd_grown(args: &LaunchArgs, adopt: govrun_view::Adopt, others: bool) -> ExitCode {
    // The one-time token, from the harness on a pipe (never the
    // environment, argv or disk); then the launcher vouches with it, so
    // the one screen it starts next is the session's first.
    #[cfg(unix)]
    let token = govrun_engines::screens::read_token_pipe().unwrap_or_default();
    #[cfg(not(unix))]
    let token = String::new();
    if token.is_empty() {
        errln!("error: no token from the harness");
        return ExitCode::from(2);
    }
    // `/launcher off`: the harness's asks arrive on the socket it alone
    // holds the other end of (vouched: its peer is this launcher's
    // parent, the harness that started it).
    #[cfg(unix)]
    let release = govrun_engines::screens::take_release_socket().map(serve_release);
    #[cfg(not(unix))]
    let release = None;
    let Some(sockets) = govrun_engines::screens::socket_dir() else {
        errln!("error: no folder for session sockets");
        return ExitCode::from(2);
    };
    match govrun_engines::screens::vouch(&sockets, adopt.task, &token) {
        Ok(true) => {}
        Ok(false) => {
            errln!("error: the session refused this launcher");
            return ExitCode::from(2);
        }
        Err(e) => {
            errln!("error: the session did not answer: {e}");
            return ExitCode::from(2);
        }
    }
    drop(token);
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    let cfg = load_config();
    let (connection, detected) = startup(&cfg, others);
    let Some(data_dir) = govrun_core::paths::data_dir() else {
        errln!("error: could not determine local data directory");
        return ExitCode::from(2);
    };
    let govrun_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not resolve the govrun binary: {e}");
            return ExitCode::from(2);
        }
    };
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let ctx = govrun_view::ViewContext {
        version: env!("CARGO_PKG_VERSION").to_string(),
        link: Some(AppLink::live(connection.clone(), &cfg.app)),
        connection,
        detected,
        enforce: govrun_native::wiring::native_enforced(args.enforce, &cwd),
        auto_approve: args.auto,
        manual_approve: args.manual,
        cwd,
        data_dir,
        govrun_bin,
        audit,
        color: color_enabled(),
        // Closes when the session ends with no other agent here, as the
        // harness alone would.
        opened: govrun_view::Opened::Harness,
        other_engines: others,
        no_auto: false,
        governance_open: governance_open(&read_config_text()),
        rail_width: launcher_widths(&read_config_text()).0,
        governance_width: launcher_widths(&read_config_text()).1,
        save_widths: Some(save_launcher_widths),
        release,
    };
    match govrun_view::run_grown(ctx, adopt) {
        Ok(code) => exit_code(code),
        Err(e) => {
            errln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

/// The launcher a harness grows into, as a process on the same terminal:
/// `govrun launch`, with the switches this run was given and the session's
/// id in its environment; a pipe on [`govrun_engines::screens::TOKEN_FD`]
/// the one-time token is written to, then closed; its error output read
/// for the reason it gives when it ends at once.
struct GrownLauncher {
    child: std::process::Child,
    token_pipe: Option<std::fs::File>,
    /// This side of the release pair (`/launcher off`), held only here.
    #[cfg(unix)]
    release: Option<std::os::unix::net::UnixStream>,
    /// The first line it wrote to its error output.
    said: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl govrun_native::Grown for GrownLauncher {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn hand(&mut self, token: &str) -> std::io::Result<()> {
        use std::io::Write;
        let mut pipe = self
            .token_pipe
            .take()
            .ok_or_else(|| std::io::Error::other("no pipe to the launcher"))?;
        pipe.write_all(format!("{token}\n").as_bytes())?;
        pipe.flush()
    }

    fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(unix)]
    fn release(&mut self) -> std::io::Result<bool> {
        let s = self
            .release
            .as_mut()
            .ok_or_else(|| std::io::Error::other("no channel to the launcher"))?;
        s.set_read_timeout(Some(govrun_engines::screens::RELEASE_WAIT))?;
        govrun_engines::screens::ask_release(s)
    }

    fn wait(&mut self) {
        let _ = self.child.wait();
    }

    fn reason(&mut self) -> Option<String> {
        let status = self.child.try_wait().ok().flatten()?;
        // Its last words arrive when its error output closes.
        if let Some(r) = self.reader.take() {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while !r.is_finished() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let said = self.said.lock().ok().and_then(|s| s.clone());
        grown_reason(status.code(), said.as_deref())
    }
}

/// The launcher's side of `/launcher off`: answers the harness's asks on
/// `s` from the view (see [`govrun_view::App::poll_release`]) on a thread
/// of its own; the view reads the requests.
#[cfg(unix)]
fn serve_release(s: std::os::unix::net::UnixStream) -> govrun_view::ReleaseRequests {
    let (tx, rx) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<bool>>();
    std::thread::spawn(move || {
        govrun_engines::screens::serve_release(s, move || {
            let (answer, answered) = std::sync::mpsc::channel();
            if tx.send(answer).is_err() {
                return false;
            }
            answered
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap_or(false)
        });
    });
    rx
}

/// Why the launcher closed: its first error line and its exit code;
/// `None` when it ended cleanly with nothing said.
fn grown_reason(code: Option<i32>, said: Option<&str>) -> Option<String> {
    let said = said
        .map(|s| s.trim().trim_start_matches("error: ").to_string())
        .filter(|s| !s.is_empty());
    match (code, said) {
        (Some(0), None) => None,
        (Some(c), Some(s)) if c != 0 => Some(format!("{s} (exit {c})")),
        (_, Some(s)) => Some(s),
        (Some(c), None) => Some(format!("exit {c}")),
        (None, None) => Some("stopped by a signal".to_string()),
    }
}

/// `govrun launch`'s arguments for the launcher plain `govrun` grows into:
/// the switches this run was given, for the sessions it starts.
fn grow_args(enforce: bool, auto: bool, manual: bool, no_lessons: bool) -> Vec<String> {
    let mut out = vec!["launch".to_string()];
    for (on, flag) in [
        (enforce, "--enforce"),
        (auto, "--auto"),
        (manual, "--manual"),
        (no_lessons, "--no-lessons"),
    ] {
        if on {
            out.push(flag.to_string());
        }
    }
    out
}

/// How plain `govrun` grows into the launcher in its own terminal.
fn grow_launcher(enforce: bool, auto: bool, manual: bool) -> govrun_native::Grow {
    Box::new(move |task: Uuid| {
        use std::process::Stdio;
        let exe = std::env::current_exe()?;
        let mut cmd = std::process::Command::new(exe);
        cmd.args(grow_args(
            enforce,
            auto,
            manual,
            govrun_core::switches::no_lessons(),
        ))
        .env(govrun_engines::screens::GROW_TASK_ENV, task.to_string())
        .env_remove(govrun_engines::screens::FIRST_SCREEN_ENV)
        .stderr(Stdio::piped());
        // The token goes down its own pipe; the terminal stays on 0, 1, 2.
        // The release pair beside it (`/launcher off`): only the launcher
        // holds the other end.
        #[cfg(unix)]
        let (mut child, token_pipe, release) = {
            let (c, w, r) = govrun_engines::screens::spawn_with_token_and_release(&mut cmd)?;
            (c, Some(w), Some(r))
        };
        #[cfg(not(unix))]
        let (mut child, token_pipe) = (cmd.spawn()?, None);
        let said = std::sync::Arc::new(std::sync::Mutex::new(None));
        let reader = child.stderr.take().map(|err| {
            let said = said.clone();
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(err).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut s) = said.lock()
                        && s.is_none()
                        && !line.trim().is_empty()
                    {
                        *s = Some(line);
                    }
                }
            })
        });
        Ok(Box::new(GrownLauncher {
            child,
            token_pipe,
            #[cfg(unix)]
            release,
            said,
            reader,
        }) as Box<dyn govrun_native::Grown>)
    })
}

/// True where plain `govrun` grows into the launcher in its own terminal:
/// a standalone harness on Unix. On Windows `/launcher` opens the launcher
/// in a new window (the session socket refuses processes the harness
/// started there).
fn grows_in_place(grow: bool, child: bool, unix: bool) -> bool {
    grow && !child && unix
}

/// Drops `name` from this process's environment when it is set. Used for
/// the view's hosted flag ([`govrun_view::HOSTED_ENV`]) before plain
/// `govrun` starts anything: a shell that exported it would otherwise
/// make the harness alone (under the view's floor) draw as a hosted tile
/// (no header, `Ctrl-G agents` in its keys and footer, with no view to
/// go to).
/// Drops every launcher-only switch ([`govrun_core::switches::
/// LAUNCHER_ONLY_ENV`], the one list) from this process's environment.
fn scrub_launcher_switches() {
    for k in govrun_core::switches::LAUNCHER_ONLY_ENV {
        scrub_env(k);
    }
}

fn scrub_env(name: &str) {
    if std::env::var_os(name).is_some() {
        // SAFETY: called on the main thread at the start of the command,
        // before any thread of this process is spawned, so nothing reads
        // the environment concurrently.
        unsafe { std::env::remove_var(name) };
    }
}

/// Auto-approve handed over by the launcher that started this harness:
/// [`govrun_view::AUTO_APPROVE_ENV`] is `1` (`--auto`) or `0`
/// (`--manual`) and the launcher's own marker
/// [`govrun_view::HOSTED_HINT_ENV`] is set beside it. Either alone (an
/// exported shell variable) changes nothing.
fn launcher_auto(var: &dyn Fn(&str) -> Option<String>) -> Option<bool> {
    if var(govrun_view::HOSTED_HINT_ENV).as_deref() != Some("1") {
        return None;
    }
    match var(govrun_view::AUTO_APPROVE_ENV).as_deref() {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// The doctor's audit line. Nothing is created or chmodded: it says
/// where the folder is, whether it exists and its mode, and, only when it
/// already is an audit folder, whether a probe can write there.
fn audit_doctor_line() -> String {
    let (dir, explicit) = audit_dir_in_force();
    let Some(dir) = dir else {
        return "audit: could not determine local data directory".to_string();
    };
    let named = if explicit { " (GOVRUN_AUDIT_DIR)" } else { "" };
    let refused = |why: &str| {
        format!(
            "audit: the audit folder {}{named} cannot be used: {why} · nothing starts until it can",
            dir.display()
        )
    };
    // The default folder may be a link (a data folder moved elsewhere):
    // it is followed. A folder the user named is vetted below.
    let meta = if explicit {
        std::fs::symlink_metadata(&dir)
    } else {
        std::fs::metadata(&dir)
    };
    let meta = match meta {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return format!("audit: {} (not created yet)", dir.display());
        }
        Err(e) => return refused(&e.to_string()),
    };
    if !meta.is_dir() {
        return refused("not a folder");
    }
    if explicit && let Err(why) = LocalAudit::vet_explicit(&dir) {
        return refused(&why);
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        format!(" · mode {:o}", meta.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = String::new();
    match LocalAudit::existing(&dir).check_writable() {
        Ok(()) => format!("audit: {}{mode} · writable", dir.display()),
        Err(e) => refused(&e.to_string()),
    }
}

/// `GOVRUN_AUDIT_DIR` when set and not empty.
fn audit_dir_env() -> Option<std::path::PathBuf> {
    std::env::var("GOVRUN_AUDIT_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
}

/// The audit folder every entry point uses (one rule everywhere):
/// `GOVRUN_AUDIT_DIR` when set (`true`: named by the user), else the
/// default.
fn audit_dir_in_force() -> (Option<std::path::PathBuf>, bool) {
    match audit_dir_env() {
        Some(d) => (Some(d), true),
        None => (LocalAudit::default_dir(), false),
    }
}

/// Opens the audit folder in force. A folder the user named is vetted
/// first ([`LocalAudit::vet_explicit`]), so a wrong path is never created
/// or chmodded. The error is the one line to print.
fn open_audit_in_force() -> Result<LocalAudit, String> {
    let (dir, explicit) = audit_dir_in_force();
    let Some(dir) = dir else {
        return Err("could not determine local data directory".to_string());
    };
    if explicit && let Err(why) = LocalAudit::vet_explicit(&dir) {
        return Err(format!(
            "the audit folder {} (GOVRUN_AUDIT_DIR) cannot be used: {why}",
            dir.display()
        ));
    }
    LocalAudit::open(&dir).map_err(|e| {
        let why = match e {
            govrun_core::Error::Io(io) => io.to_string(),
            e => e.to_string(),
        };
        format!(
            "the audit folder {} cannot be written: {why}",
            dir.display()
        )
    })
}

/// [`open_audit_in_force`], proven to take a record before anything
/// runs: nothing runs unrecorded. The error is the one line to print,
/// naming the folder and the reason.
fn audit_ready() -> Result<LocalAudit, String> {
    let audit = open_audit_in_force()?;
    audit.check_writable().map_err(|e| {
        format!(
            "the audit folder {} cannot be written: {e}",
            audit.dir().display()
        )
    })?;
    Ok(audit)
}

// ---- config ---------------------------------------------------------------

/// Whether the offline profile stops a price check: the user's own
/// config turns search off, and the user's `default_model` or this
/// folder's policy `[model] model` is a local model. A repository can only
/// add to the refusal (a local model); it never lifts it.
fn prices_offline(user_config: &str, policy_text: Option<&str>) -> bool {
    let user = Config::from_toml_str(user_config)
        .ok()
        .and_then(|c| c.default_model);
    let repo = policy_text
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("model")?.get("model")?.as_str().map(str::to_string));
    [user, repo]
        .into_iter()
        .flatten()
        .any(|m| govrun_native::setup::offline_profile(&m, Some(user_config)))
}

/// `govrun prices check|reset|show` with the real surroundings: the
/// governed download, the terminal, the audit folder in force.
fn cmd_prices(cmd: PricesCmd) -> ExitCode {
    let (Some(config_dir), Some(data_dir)) = (
        govrun_core::paths::config_dir(),
        govrun_core::paths::data_dir(),
    ) else {
        errln!("govrun prices: could not determine the config directory");
        return ExitCode::FAILURE;
    };
    let user_config = read_config_text();
    let policy_text = std::env::current_dir()
        .ok()
        .and_then(|d| std::fs::read_to_string(d.join(".govrun").join("policy.toml")).ok());
    let ctx = govrun_native::prices_cli::Ctx {
        config_dir: &config_dir,
        data_dir: &data_dir,
        user_config: &user_config,
        offline: prices_offline(&user_config, policy_text.as_deref()),
        tty: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        session: govrun_native::prices_cli::Session::from_marker(
            std::env::var_os(govrun_core::ext::SESSION_MARKER).as_deref(),
        ),
        now: chrono::Utc::now(),
    };
    // One audit agent per run: its rows are the changes this run made.
    let task = Uuid::new_v4();
    let opened = open_audit_in_force();
    let mut record = |what: &str| -> Result<(), String> {
        let audit = opened.as_ref().map_err(|e| e.clone())?;
        audit
            .append(&Event {
                id: Uuid::new_v4(),
                task_id: task,
                at: chrono::Utc::now(),
                kind: EventKind::Flag {
                    severity: govrun_core::Severity::Low,
                    rule: "price-file".to_string(),
                    what: govrun_core::visible::visible(what),
                    where_to: None,
                },
                prev: None,
            })
            .map_err(|e| e.to_string())
    };
    let audit: Result<&mut govrun_native::prices_cli::Audit, String> = match &opened {
        Ok(_) => Ok(&mut record),
        Err(e) => Err(e.clone()),
    };
    let mut out = std::io::stdout();
    let code = match cmd {
        PricesCmd::Check { providers, apply } => {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    errln!("govrun prices: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let mut fetch = |req: &govrun_tools::getfile::Request<'_>| {
                rt.block_on(govrun_tools::getfile::get_file(
                    req,
                    govrun_provider::prices::FILE_CAP,
                    Duration::from_secs(20),
                    &govrun_tools::getfile::Seam::default(),
                ))
            };
            let mut ask = |q: &str| {
                print!("{q}");
                let _ = std::io::stdout().flush();
                let mut a = String::new();
                match std::io::stdin().read_line(&mut a) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => Some(a),
                }
            };
            govrun_native::prices_cli::check(
                &ctx, &providers, apply, &mut fetch, &mut ask, audit, &mut out,
            )
        }
        PricesCmd::Reset => govrun_native::prices_cli::reset(&ctx, audit, &mut out),
        PricesCmd::Show => govrun_native::prices_cli::show(&ctx, &mut out),
    };
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code as u8)
    }
}

/// The config file's text, or empty when there is none.
fn read_config_text() -> String {
    Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// True when the launcher is on: `GOVRUN_LAUNCHER=1` for this run, or
/// `[launcher] enabled = true` in the config. Off by default.
fn launcher_enabled(env: Option<&str>, config_text: &str) -> bool {
    if env.is_some_and(|v| matches!(v.trim(), "1" | "true" | "on")) {
        return true;
    }
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("launcher")?.get("enabled")?.as_bool())
        .unwrap_or(false)
}

/// Whether the launcher opens (`govrun launch`, `n`, `/launcher`): `[launcher]
/// enabled` (or `GOVRUN_LAUNCHER=1`), which also turns the other engines
/// on; `GOVRUN_LAUNCHER=native` opens it with the native harness alone
/// (the evals' sandbox). Off by default.
fn launcher_open(env: Option<&str>, config_text: &str) -> bool {
    env.is_some_and(|v| v.trim() == "native") || launcher_enabled(env, config_text)
}

/// `govrun doctor`'s launcher line: `launcher: off (default)` while the
/// config does not set it, else `launcher: on|off`.
fn launcher_doctor_line(on: bool, config_text: &str) -> String {
    let set = config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("launcher")?.get("enabled")?.as_bool())
        .is_some();
    if on || set {
        format!("launcher: {}", on_off(on))
    } else {
        "launcher: off (default)".to_string()
    }
}

/// The governance column starts collapsed (the default);
/// `[launcher] governance = "open"` starts it open.
fn governance_open(config_text: &str) -> bool {
    // `GOVRUN_GOVERNANCE=open|collapsed` overrides the config for one run.
    if let Ok(v) = std::env::var("GOVRUN_GOVERNANCE") {
        return v.trim() != "collapsed";
    }
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| Some(t.get("launcher")?.get("governance")?.as_str()? != "collapsed"))
        .unwrap_or(false)
}

/// `[launcher] rail_width` and `governance_width`: the widths the user
/// chose for the launcher's rail and governance column (`None`: absent or
/// not a number; the view clamps them, see [`govrun_view::layout::
/// resolve_widths`]).
fn launcher_widths(config_text: &str) -> (Option<u16>, Option<u16>) {
    let t = config_text.parse::<toml::Table>().ok();
    let get = |k: &str| {
        t.as_ref()?
            .get("launcher")?
            .get(k)?
            .as_integer()
            .and_then(|v| u16::try_from(v).ok())
    };
    (get("rail_width"), get("governance_width"))
}

/// `text` with `[launcher] rail_width` and `governance_width` set, or
/// removed where `None` (back at the default), edited in place as
/// [`set_launcher_key`] edits it.
fn set_launcher_widths(
    text: &str,
    rail: Option<u16>,
    column: Option<u16>,
) -> Result<String, String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        e.to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    let any = rail.is_some() || column.is_some();
    if !doc.contains_key("launcher") {
        if !any {
            return Ok(doc.to_string());
        }
        doc.insert("launcher", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let Some(t) = doc["launcher"].as_table_like_mut() else {
        return Err("`launcher` is not a table".to_string());
    };
    for (key, v) in [("rail_width", rail), ("governance_width", column)] {
        match v {
            Some(w) => {
                t.insert(key, toml_edit::value(i64::from(w)));
            }
            None => {
                t.remove(key);
            }
        }
    }
    Ok(doc.to_string())
}

/// Saves the launcher's widths into the user config (see
/// [`set_launcher_widths`]): atomic, and never over a config that does
/// not parse. Best effort: the view runs on with the widths either way.
fn save_launcher_widths(rail: Option<u16>, column: Option<u16>) {
    if let Some(path) = Config::path() {
        save_widths_at(&path, rail, column);
    }
}

/// [`save_launcher_widths`] into the config at `path`.
fn save_widths_at(path: &std::path::Path, rail: Option<u16>, column: Option<u16>) {
    let text = match govrun_native::setup::read_optional(path) {
        Ok(t) => t.unwrap_or_default(),
        Err(_) => return,
    };
    if let Ok(out) = set_launcher_widths(&text, rail, column)
        && out != text
    {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = govrun_native::setup::write_atomic(path, &out);
    }
}

/// The config as `govrun config` shows it: defaults when the text does
/// not parse (that command never stops on it). GovRun's own sections,
/// `[launcher]` and `[model]`, are skipped by the shared parser.
fn config_from_text(text: &str) -> Config {
    Config::from_toml_str(text).unwrap_or_default()
}

/// The config at `path`: defaults when there is no path or no file; an
/// error naming the file when it cannot be read or does not parse.
fn load_config_at(path: Option<&std::path::Path>) -> Result<Config, String> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(path) {
        Ok(text) => Config::from_toml_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Loads the config. A missing file means defaults; a file that cannot be
/// read or does not parse stops GovRun (exit 2) rather than running
/// without the user's `[budget]`, `[web]` and `[egress]`.
fn load_config() -> Config {
    match load_config_at(Config::path().as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("govrun: the config cannot be loaded; fix it or move it aside.\n{e}");
            std::process::exit(2);
        }
    }
}

/// `text` with `[launcher] enabled = <on>`, edited in place: comments,
/// order and every other key are kept, and a `[launcher]` table written
/// with a comment, dotted or inline is found rather than duplicated. Text
/// that does not parse is an error.
fn set_launcher_key(text: &str, on: bool) -> Result<String, String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        e.to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    if !doc.contains_key("launcher") {
        doc.insert("launcher", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    match doc["launcher"].as_table_like_mut() {
        Some(t) => {
            t.insert("enabled", toml_edit::value(on));
            Ok(doc.to_string())
        }
        None => Err("`launcher` is not a table".to_string()),
    }
}

/// Sets `[gate] auto_approve` in the user's config text, every other key
/// kept (as [`set_launcher_key`] does for `[launcher]`).
fn set_gate_auto_key(text: &str, on: bool) -> Result<String, String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        e.to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    if !doc.contains_key("gate") {
        doc.insert("gate", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    match doc["gate"].as_table_like_mut() {
        Some(t) => {
            t.insert("auto_approve", toml_edit::value(on));
            Ok(doc.to_string())
        }
        None => Err("`gate` is not a table".to_string()),
    }
}

/// `govrun config auto`'s line: the user's setting, or the default.
fn auto_config_line(text: &str) -> String {
    match govrun_core::config::auto_approve_from(text) {
        Some(on) => format!("auto-approve: {}", on_off(on)),
        None => "auto-approve: on (default)".to_string(),
    }
}

/// `govrun config`: prints the settings, or sets `launcher on|off`. A
/// config that cannot be read or parsed is never overwritten.
fn cmd_config(key: Option<&str>, value: Option<&str>) -> ExitCode {
    let path = Config::path();
    let text = match path.as_deref().map(govrun_native::setup::read_optional) {
        Some(Ok(t)) => t.unwrap_or_default(),
        Some(Err(e)) => {
            errln!("error: {e}");
            return ExitCode::from(1);
        }
        None => String::new(),
    };
    match (key, value) {
        (None, _) => {
            for l in config_lines(path.as_deref(), &text) {
                outln!("{l}");
            }
            ExitCode::SUCCESS
        }
        (Some("launcher"), None) => {
            outln!("launcher: {}", on_off(launcher_enabled(None, &text)));
            ExitCode::SUCCESS
        }
        (Some("launcher"), Some(v)) => {
            let on = match v {
                "on" | "true" => true,
                "off" | "false" => false,
                _ => {
                    errln!("error: govrun config launcher takes on or off");
                    return ExitCode::from(2);
                }
            };
            let Some(path) = path else {
                errln!("error: could not determine config directory");
                return ExitCode::from(2);
            };
            match config_write(&path, &text, on) {
                Ok(()) => {
                    outln!("launcher: {}", on_off(on));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    errln!("error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        (Some("notify"), None) => {
            outln!(
                "{}",
                govrun_native::notify::state_line(&govrun_core::config::notify_from(&text))
            );
            outln!("{}", config_path_line(path.as_deref(), &text));
            ExitCode::SUCCESS
        }
        (Some("notify"), Some(v)) => {
            let on = match v {
                "on" => true,
                "off" => false,
                _ => {
                    errln!("error: govrun config notify takes on or off");
                    return ExitCode::from(2);
                }
            };
            let Some(path) = path else {
                errln!("error: could not determine config directory");
                return ExitCode::from(2);
            };
            match govrun_native::notify::save(&path, on) {
                Ok(()) => {
                    outln!("notify: {}", on_off(on));
                    outln!("config: {}", path.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    errln!("error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        (Some("auto"), None) => {
            outln!("{}", auto_config_line(&text));
            outln!("{}", config_path_line(path.as_deref(), &text));
            ExitCode::SUCCESS
        }
        (Some("auto"), Some(v)) => {
            let on = match v {
                "on" => true,
                "off" => false,
                _ => {
                    errln!("error: govrun config auto takes on or off");
                    return ExitCode::from(2);
                }
            };
            let Some(path) = path else {
                errln!("error: could not determine config directory");
                return ExitCode::from(2);
            };
            let written = set_gate_auto_key(&text, on)
                .map_err(|e| {
                    format!(
                        "{}: {e} (fix it or remove it; nothing was written)",
                        path.display()
                    )
                })
                .and_then(|out| {
                    govrun_native::setup::write_atomic(&path, &out)
                        .map_err(|e| format!("{}: {e}", path.display()))
                });
            match written {
                Ok(()) => {
                    outln!("auto-approve: {}", on_off(on));
                    outln!("config: {}", path.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    errln!("error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        (Some(other), _) => {
            errln!("error: unknown setting '{other}' (settings: launcher, notify, auto)");
            ExitCode::from(2)
        }
    }
}

/// Writes the launcher key into the config at `path` (whose current text
/// is `text`): refused when the text does not parse, atomic otherwise.
fn config_write(path: &std::path::Path, text: &str, on: bool) -> Result<(), String> {
    let out = set_launcher_key(text, on).map_err(|e| {
        format!(
            "{}: {e} (fix it or remove it; nothing was written)",
            path.display()
        )
    })?;
    govrun_native::setup::write_atomic(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// `govrun config`'s lines: the file, then each setting.
fn config_lines(path: Option<&std::path::Path>, text: &str) -> Vec<String> {
    let cfg = config_from_text(text);
    vec![
        config_path_line(path, text),
        format!("launcher: {}", on_off(launcher_enabled(None, text))),
        format!(
            "key variable: {}",
            govrun_native::setup::Choice::from_parts(None, Some(text))
                .key_var()
                .unwrap_or_default()
        ),
        format!(
            "app: {}{}",
            cfg.app.host,
            cfg.app.port.map(|p| format!(":{p}")).unwrap_or_default()
        ),
        govrun_native::notify::state_line(&govrun_core::config::notify_from(text)),
    ]
}

/// `config: <path>`, or why there is none or it is missing.
fn config_path_line(path: Option<&std::path::Path>, text: &str) -> String {
    match path {
        Some(p) if !text.is_empty() => format!("config: {}", p.display()),
        Some(p) => format!("config: {} (not found, using defaults)", p.display()),
        None => "config: could not determine config directory".to_string(),
    }
}

/// The native harness's line in `engines`, listed first.
const NATIVE_LINE: &str =
    "native harness, built in (govrun harness; model default claude-sonnet-5)";

/// Printed once when `--enforce` is given for a launched engine.
const ENFORCE_NATIVE_ONLY: &str = "enforce applies to the native harness only";

/// True when `--enforce` means something for this command line: the
/// native harness, standalone or picked with `--engine govrun`.
fn enforce_applies(cli: &Cli) -> bool {
    match &cli.command {
        Some(Command::Harness { .. }) | None => true,
        // No engine: the view's form can still start the native harness.
        Some(Command::Launch(a)) => a
            .engine
            .as_deref()
            .is_none_or(|e| EngineId::from_str(e) == Ok(EngineId::Native)),
        Some(_) => false,
    }
}

/// `doctor`'s native harness lines, from the key's presence and the
/// default model's window.
fn native_doctor_lines(
    var: &str,
    key: Option<&str>,
    default: Option<(String, u32)>,
) -> Vec<String> {
    let present = key.is_some_and(|k| !k.trim().is_empty());
    let mut out = Vec::new();
    match (present, default) {
        (true, Some((model, window))) => out.push(format!(
            "native harness: ready (model default {model}, window {})",
            govrun_native::window_text(window)
        )),
        (true, None) => {
            out.push("native harness: not ready: default model not in the catalog".to_string())
        }
        (false, _) => out.push(format!("native harness: not ready: {var} absent")),
    }
    out.push(format!(
        "key {var}: {}",
        if present { "present" } else { "absent" }
    ));
    out
}

/// `govrun models`: one line per catalog entry, with the models installed
/// on a local Ollama server that answers within its probe
/// ([`govrun_provider::Catalog::with_local_ollama`]; `ollama (local)` rows),
/// and nothing added when none answers; the price note last.
fn models_lines() -> Vec<String> {
    models_lines_for(&models_catalog())
}

/// The catalog `govrun models` prints: the user config's price
/// corrections applied, then the installed local models.
fn models_catalog() -> govrun_provider::Catalog {
    // An Ollama host outside the pin ([egress].allow) is never probed.
    let catalog = govrun_provider::Catalog::for_user();
    match govrun_native::wiring::ollama_config() {
        Ok(ollama) => catalog.with_local_ollama(&ollama),
        Err(_) => catalog,
    }
}

/// `govrun models --json`: every entry with every field (prices in USD
/// per million tokens, `source_url` and `source_date`), as one array.
fn models_json(catalog: &govrun_provider::Catalog) -> String {
    // A base URL is printed without credentials or secrets.
    let all: Vec<govrun_provider::ModelInfo> = catalog
        .iter()
        .cloned()
        .map(|mut m| {
            m.base_url = m.base_url.as_deref().map(govrun_provider::pin::shown_url);
            m
        })
        .collect();
    serde_json::to_string_pretty(&all).unwrap_or_else(|_| "[]".to_string())
}

/// The `govrun models` table for `catalog`: one line per entry, the
/// price columns in USD per 1M tokens, then the two-line price note.
fn models_lines_for(catalog: &govrun_provider::Catalog) -> Vec<String> {
    let mut out = vec![format!(
        "{:<28} {:<10} {:>8} {:>8}  {:<38}  {}",
        "model", "provider", "window", "output", "price", "source"
    )];
    for m in catalog.iter() {
        let source = if m.is_price_override() {
            format!("your config ({})", m.source_date)
        } else {
            format!("{} ({})", m.source_url, m.source_date)
        };
        out.push(format!(
            "{:<28} {:<10} {:>8} {:>8}  {:<38}  {}",
            m.id,
            m.provider,
            govrun_native::window_text(m.context_window),
            govrun_native::window_text(m.max_output),
            m.price_text(),
            source
        ));
        if let Some(note) = m.build_note() {
            out.last_mut()
                .expect("pushed")
                .push_str(&format!(" · {note}"));
        }
        if m.tool_use_untested() {
            out.last_mut()
                .expect("pushed")
                .push_str(&format!(" · {}", govrun_provider::TOOL_USE_UNTESTED));
        }
    }
    out.extend(decision_lines(catalog));
    out.extend(
        govrun_tui::brand::PRICE_FOOTER
            .iter()
            .map(|l| l.to_string()),
    );
    out
}

/// The `decision models` section of `govrun models`: a blank line, the
/// heading, a column header and one row per `[[decision]]` entry, its note
/// saying it answers questions and writes no text. Empty when the catalog
/// lists none.
fn decision_lines(catalog: &govrun_provider::Catalog) -> Vec<String> {
    let rows: Vec<String> = catalog
        .decisions()
        .map(|d| {
            format!(
                "{:<28} {:<10} {:>8}  {:<38}  {:<18}  {} ({})",
                d.id,
                d.provider,
                govrun_native::window_text(d.context_window),
                d.price_text(),
                "answers, not text",
                d.source_url,
                d.source_date
            )
        })
        .collect();
    if rows.is_empty() {
        return rows;
    }
    let mut out = vec![
        String::new(),
        "decision models".to_string(),
        format!(
            "{:<28} {:<10} {:>8}  {:<38}  {:<18}  {}",
            "model", "provider", "window", "price", "note", "source"
        ),
    ];
    out.extend(rows);
    out
}

/// The brief `govrun init` writes, with the `## Commands` section filled
/// for the stack found in `dir` (Rust, Node, Python), else placeholders.
fn brief_template(dir: &std::path::Path) -> String {
    let has = |f: &str| dir.join(f).is_file();
    let commands: &[(&str, &str)] = if has("Cargo.toml") {
        &[
            ("fmt", "cargo fmt --all"),
            ("check", "cargo build"),
            ("lint", "cargo clippy -- -D warnings"),
            ("test", "cargo test"),
        ]
    } else if has("package.json") {
        &[
            ("fmt", "npm run format"),
            ("check", "npm run build"),
            ("lint", "npm run lint"),
            ("test", "npm test"),
        ]
    } else if has("pyproject.toml") || has("requirements.txt") || has("setup.py") {
        &[
            ("fmt", "ruff format"),
            ("check", "python -m compileall -q ."),
            ("lint", "ruff check"),
            ("test", "pytest -q"),
        ]
    } else {
        &[("fmt", ""), ("check", ""), ("lint", ""), ("test", "")]
    };
    let mut out = format!(
        "# Project brief\n\n{} reads this file at the start of every session.\n\n## Goal\n\nWhat this repository is for, in a sentence or two.\n\n## Rules\n\n- Conventions the agent must follow.\n\nThe commands below run directly, without a shell (no pipes, && or redirects).\n\n## Commands\n\n",
        govrun_tui::PRODUCT
    );
    for (name, cmd) in commands {
        if cmd.is_empty() {
            out.push_str(&format!("- {name}:\n"));
        } else {
            out.push_str(&format!("- {name}: {cmd}\n"));
        }
    }
    out.push_str("\n## Never touch\n\n- Files or folders the agent must leave alone.\n");
    out
}

/// `govrun init`'s closing lines with the coverage line as `govrun doctor`
/// shows it: the template brief `init` just wrote reads `brief · template`
/// with what to add, not `brief ✗`. Wrapped as doctor wraps it.
fn init_report(dir: &std::path::Path, mut lines: Vec<String>) -> Vec<String> {
    if lines
        .last()
        .is_some_and(|l| l.starts_with("harness coverage"))
    {
        lines.pop();
        let harness = doctor::harness_lines(dir);
        for l in harness
            .iter()
            .take(1)
            .chain(harness.iter().filter(|l| l.starts_with("  brief ")))
        {
            lines.extend(doctor::wrap(l, doctor::WRAP));
        }
    }
    lines
}

/// Writes `.govrun/` under `dir`; an existing file is kept. One line per
/// file: `wrote <path>` or `kept <path>`.
fn init_in(dir: &std::path::Path) -> std::io::Result<Vec<String>> {
    let root = dir.join(".govrun");
    std::fs::create_dir_all(root.join("memory"))?;
    let brief = brief_template(dir);
    let policy = govrun_govern::Policy::default_text(govrun_tui::PRODUCT);
    let files: [(&str, &str); 3] = [
        ("brief.md", brief.as_str()),
        ("policy.toml", policy.as_str()),
        (".gitignore", "sessions/\nspill/\ncheckpoints/\n"),
    ];
    let mut out = Vec::new();
    for (name, body) in files {
        let path = root.join(name);
        let shown = format!(".govrun/{name}");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(body.as_bytes())?;
                out.push(format!("wrote {shown}"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                out.push(format!("kept {shown}"));
            }
            Err(e) => return Err(e),
        }
    }
    out.push("memory .govrun/memory/".to_string());
    Ok(out)
}

/// `govrun harness`'s arguments.
struct HarnessCli {
    model: Option<String>,
    /// `--effort`, unparsed (checked first in [`cmd_harness`]).
    effort: Option<String>,
    resume: Option<String>,
    cwd: Option<std::path::PathBuf>,
    child: bool,
    task: Option<String>,
    name: Option<String>,
    prompt: Vec<String>,
    enforce: bool,
    /// `--auto` (or the launcher's hand-over, see [`launcher_auto`]).
    auto: bool,
    /// `--manual` (or the launcher's hand-over).
    manual: bool,
    /// One muted line under the harness's welcome, shown until the first
    /// turn: why the harness runs alone (the window is under the view's
    /// floor). `None` shows none.
    opening_note: Option<String>,
    /// Plain `govrun`: the harness grows into the launcher in its own
    /// terminal (`n n`, `/launcher`).
    grow: bool,
    /// `--resume-on-reset`.
    resume_on_reset: Option<bool>,
}

/// The error `--effort` prints for a word that is not a level.
const EFFORT_ERROR: &str = "error: --effort: expected low, medium, high or max";

/// `--effort`: `Ok(None)` when absent, the level when it is one of the four
/// words, else prints [`EFFORT_ERROR`] and gives exit code 2.
fn effort_arg(word: Option<&str>) -> Result<Option<govrun_provider::Effort>, u8> {
    match word.map(str::parse::<govrun_provider::Effort>) {
        None => Ok(None),
        Some(Ok(level)) => Ok(Some(level)),
        Some(Err(_)) => {
            errln!("{EFFORT_ERROR}");
            Err(2)
        }
    }
}

/// `govrun harness`: the native harness on this terminal, standalone or
/// (hidden `--child`) inside a launcher tile.
fn cmd_harness(h: HarnessCli) -> ExitCode {
    // A broken config stops the run before anything starts (exit 2).
    load_config();
    // Read once, then gone from this process: nothing it starts inherits
    // it, and it counts only beside the launcher's marker.
    let launcher_auto = launcher_auto(&|k| std::env::var(k).ok());
    scrub_env(govrun_view::AUTO_APPROVE_ENV);
    let effort = match effort_arg(h.effort.as_deref()) {
        Ok(e) => e,
        Err(code) => return ExitCode::from(code),
    };
    let task = match h.task.as_deref().map(Uuid::parse_str) {
        Some(Ok(id)) => Some(id),
        Some(Err(e)) => {
            errln!("error: --task: {e}");
            return ExitCode::from(2);
        }
        None => None,
    };
    let cwd = match h.cwd.map(Ok).unwrap_or_else(std::env::current_dir) {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    let on_a_terminal = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
    if !h.child && !on_a_terminal {
        errln!("error: govrun needs a terminal");
        return ExitCode::from(2);
    }
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    // In a tile the launcher passes the app's address; standalone looks,
    // at `GOVRUN_APP_URL` first when it is set (checked with /health).
    let cfg = load_config();
    let (connection, link) = app_connection(&cfg, h.child);
    let mascot = govrun_tui::MascotMode::from_env(std::env::var("GOVRUN_MASCOT").ok().as_deref());
    let prompt = h.prompt.join(" ");
    // The key comes from the model choice's variable (never written).
    let providers = govrun_native::wiring::factory_for(&cwd);
    // `[remote]` from the user config only (off when unset).
    let remote = match govrun_core::config::user_remote() {
        Ok(r) => r,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let setup = govrun_native::Setup {
        args: govrun_native::HarnessArgs {
            task,
            name: h.name,
            model: h.model,
            effort,
            enforce: h.enforce,
            auto: h.auto || launcher_auto == Some(true),
            manual: h.manual || launcher_auto == Some(false),
            // A launcher tile (`--child`) follows the same order as a plain
            // run; a team child never auto-approves (`BuildInput::child`).
            user_auto: govrun_core::config::user_auto_approve(),
            auto_fallback: true,
            resume: h.resume,
            cwd,
            prompt: (!prompt.trim().is_empty()).then_some(prompt),
            resume_on_reset: h.resume_on_reset,
        },
        audit,
        providers,
        connection,
        link: Some(link),
        standalone: !h.child,
        color: color_enabled(),
        mascot: mascot != govrun_tui::MascotMode::Off,
        animate: mascot == govrun_tui::MascotMode::Animate,
        launcher: launcher_open(
            std::env::var("GOVRUN_LAUNCHER").ok().as_deref(),
            &read_config_text(),
        ),
        version: env!("CARGO_PKG_VERSION").to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: h.opening_note,
        grow: grows_in_place(h.grow, h.child, cfg!(unix))
            .then(|| grow_launcher(h.enforce, h.auto, h.manual)),
        budget: None,
        limit_wait: None,
        idle_limit: None,
        remote,
        remote_channel: None,
        decisions: None,
        user_config: None,
        images: None,
        notifier: Some(Box::new(govrun_native::notify::TerminalNotifier::new())),
    };
    exit_code(govrun_native::run_terminal(setup))
}

/// `govrun engines`: the native harness, then (with the other engines on)
/// each launched engine found on PATH.
fn cmd_engines(others: bool) {
    outln!("{:<12} {NATIVE_LINE}", EngineId::Native.as_str());
    if !others {
        return;
    }
    let detected = govrun_engines::detect_all();
    if detected.is_empty() {
        outln!("no launched engines found on PATH");
        return;
    }
    for d in detected {
        let version = d.version.clone().unwrap_or_else(|| "unknown".to_string());
        outln!("{:<12} {:<40} {}", d.id.as_str(), d.path.display(), version);
    }
}

/// `doctor`'s provider lines, one per provider the harness runs: its key
/// variable present or absent (never the value), its endpoint override,
/// and for a local server whether it answers.
fn provider_doctor_lines(
    env: &dyn Fn(&str) -> Option<String>,
    reachable: impl Fn(&govrun_provider::ProviderEntry) -> Option<usize>,
) -> Vec<String> {
    govrun_provider::providers()
        .iter()
        .map(|p| {
            let key = match p.env_key {
                Some(k) if env(k).is_some_and(|v| !v.trim().is_empty()) => format!("{k} present"),
                Some(k) if p.needs_key => format!("{k} absent"),
                Some(k) => format!("{k} absent (optional)"),
                None => match reachable(p) {
                    Some(0) => "local server reachable".to_string(),
                    Some(1) => "local server reachable · 1 model".to_string(),
                    Some(n) => format!("local server reachable · {n} models"),
                    None => "local server not reachable".to_string(),
                },
            };
            let base = if env(p.base_url_env).is_some_and(|v| !v.trim().is_empty()) {
                format!(" · {} set", p.base_url_env)
            } else {
                String::new()
            };
            format!("provider {}: {} · {key}{base}", p.id, p.name)
        })
        .collect()
}

/// The headless child's environment, as the team's runner sets it.
#[derive(Debug, Default, PartialEq)]
struct ChildEnv {
    tools: Option<Vec<String>>,
    budget: Option<u64>,
    depth: u8,
    parent: Option<String>,
    log: Option<std::path::PathBuf>,
    cost_file: Option<std::path::PathBuf>,
}

impl ChildEnv {
    fn read(env: &dyn Fn(&str) -> Option<String>) -> ChildEnv {
        let get = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        ChildEnv {
            // Present but empty is a grant of no tools, never all of them.
            tools: env(govrun_team::runner::ENV_TOOLS).map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }),
            budget: get(govrun_team::runner::ENV_BUDGET).and_then(|b| b.trim().parse().ok()),
            depth: get(govrun_team::runner::ENV_DEPTH)
                .and_then(|d| d.trim().parse().ok())
                .unwrap_or(1),
            parent: get(govrun_team::runner::ENV_PARENT),
            log: get(govrun_team::runner::ENV_LOG).map(std::path::PathBuf::from),
            cost_file: get(govrun_team::runner::ENV_COST_FILE).map(std::path::PathBuf::from),
        }
    }
}

/// `govrun run`: one task headless for a parent's team. Only the answer
/// goes to stdout; the cost goes to the cost file as one integer line.
/// `govrun run`'s child arguments.
struct ChildCli {
    task: Option<String>,
    parent: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    perm: Vec<String>,
    prompt: Vec<String>,
}

/// The parent's limit wait as a child's command line gives it
/// (`--resume-on-reset`, `--limit-wait-max`); `None` when neither came.
fn child_parent_limit(
    resume_on_reset: Option<bool>,
    max_secs: Option<u64>,
) -> Option<(bool, std::time::Duration)> {
    if resume_on_reset.is_none() && max_secs.is_none() {
        return None;
    }
    Some((
        resume_on_reset.unwrap_or(true),
        max_secs.map_or(
            govrun_core::limits::DEFAULT_WAIT_MAX,
            std::time::Duration::from_secs,
        ),
    ))
}

fn cmd_child(c: ChildCli, parent_limit: Option<(bool, std::time::Duration)>) -> ExitCode {
    // A broken config stops the run before anything starts (exit 2).
    load_config();
    let ChildCli {
        task,
        parent,
        model,
        mode,
        perm,
        prompt,
    } = c;
    // Only `ask` and `deny` are accepted: a child is never loosened.
    let perms = match perm
        .iter()
        .map(|p| govrun_govern::parse_child_perm(p))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(p) => p,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let env = ChildEnv::read(&|k| std::env::var(k).ok());
    // The cost file is written on every way out, the spend so far.
    let spent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let _cost = CostGuard {
        path: env.cost_file.clone(),
        spent: spent.clone(),
    };
    let prompt = prompt.join(" ");
    if prompt.trim().is_empty() {
        errln!("error: govrun run needs a task after --");
        return ExitCode::from(2);
    }
    let task_id = match task.as_deref().map(Uuid::parse_str) {
        Some(Ok(id)) => id,
        Some(Err(e)) => {
            errln!("error: --task: {e}");
            return ExitCode::from(2);
        }
        None => Uuid::new_v4(),
    };
    let _ = parent.or(env.parent.clone());
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    // The safety floor: a child never runs wider than its parent passed.
    if let Err(hit) = child_floor_check(&cwd, mode.as_deref(), &|k| std::env::var(k).ok()) {
        errln!("error: blocked by the safety floor: {}", hit.reason());
        return ExitCode::from(2);
    }
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let choice = govrun_native::setup::Choice::load(&cwd);
    let model = model
        .or(choice.model.clone())
        .unwrap_or_else(|| govrun_core::NATIVE_DEFAULT_MODEL.to_string());
    let args = govrun_native::HeadlessArgs {
        task_id,
        model,
        prompt,
        cwd: cwd.clone(),
        tools: env.tools.clone(),
        budget_micro_usd: env.budget,
        log: env.log.clone(),
        parent_mode: mode,
        perms,
        spent: spent.clone(),
        audit_dir: Some(audit.dir().to_path_buf()),
        audit: std::sync::Arc::new(audit),
        providers: govrun_native::wiring::factory_for(&cwd),
        budget: None,
        limit_wait: None,
        parent_limit,
    };
    finish_child(run_caught(|| govrun_native::run_headless(args)))
}

/// `govrun run --queue <file>`: the file's tasks run one after the other
/// in one session, headless, each as its own turn under the session's
/// gate and budget; a usage limit is waited out unless
/// `--resume-on-reset=false`. Progress goes to stderr, the receipt (with
/// its `queue` section) to stdout. An ask nobody can answer here is
/// denied and the task goes on.
/// The app connection and its live link, for the harness and the headless
/// queue alike. `GOVRUN_APP_URL` is checked first when set; the app may
/// start later, so the link looks again every 30 seconds and fails open.
fn app_connection(cfg: &Config, child: bool) -> (Connection, AppLink) {
    let connection = if child {
        Connection::from_env()
    } else if std::env::var(govrun_app::APP_URL_ENV).is_ok_and(|u| !u.trim().is_empty()) {
        match Connection::from_env() {
            Connection::Connected(c) if c.health() => Connection::Connected(c),
            _ => Connection::NotConnected,
        }
    } else {
        AppClient::discover(&cfg.app)
    };
    let link = AppLink::live(connection.clone(), &cfg.app);
    (connection, link)
}

fn cmd_queue(
    file: &std::path::Path,
    model: Option<String>,
    enforce: bool,
    (auto, manual): (bool, bool),
    resume_on_reset: Option<bool>,
) -> ExitCode {
    // A broken config stops the run before anything starts (exit 2).
    let cfg = load_config();
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            errln!("error: --queue {}: {e}", file.display());
            return ExitCode::from(2);
        }
    };
    let tasks = govrun_native::queue::parse_file(&text);
    if tasks.is_empty() {
        errln!(
            "error: --queue {}: no tasks (one per line, # for comments)",
            file.display()
        );
        return ExitCode::from(2);
    }
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let choice = govrun_native::setup::Choice::load(&cwd);
    // A decision model answers questions; it never generates the work.
    if choice.decision.is_some() {
        choice.register_key_commands();
        let resolve = |k: &str| govrun_core::session_keys::resolve(k);
        let env = govrun_native::setup::Env {
            var: &resolve,
            ollama: govrun_native::setup::ollama_reachable(),
        };
        if let Some(line) =
            govrun_native::setup::decision_without_llm(model.as_deref(), &choice, &env)
        {
            errln!("error: {line}");
            return ExitCode::from(2);
        }
    }
    let model = model.or(choice.model.clone());
    let mut setup = govrun_native::Setup::new(
        govrun_native::HarnessArgs {
            model,
            enforce,
            auto,
            manual,
            user_auto: govrun_core::config::user_auto_approve(),
            auto_fallback: true,
            cwd: cwd.clone(),
            resume_on_reset,
            ..Default::default()
        },
        audit,
        govrun_native::wiring::factory_for(&cwd),
    );
    setup.standalone = true;
    setup.version = env!("CARGO_PKG_VERSION").to_string();
    // The same app link as the interactive harness: tool calls reach the
    // app, its permission rules apply, and no app means a local-only run.
    let (connection, link) = app_connection(&cfg, false);
    setup.connection = connection;
    setup.link = Some(link);
    setup.remote = match govrun_core::config::user_remote() {
        Ok(r) => r,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let progress = |l: &str| errln!("{l}");
    match govrun_native::run_queue(setup, tasks, &progress) {
        Ok(out) => {
            for l in &out.lines {
                outln!("{l}");
            }
            if out.all_done {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            errln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

/// `govrun doctor`'s policy rule warnings: the previous template's deny
/// for force-push and amend still in the file, and a repository deny a
/// built-in ask before it makes unreachable.
fn rule_doctor_lines(
    policy: &Result<govrun_govern::Policy, govrun_govern::PolicyError>,
) -> Vec<String> {
    let Ok(p) = policy else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if p.has_old_builtin_deny() {
        out.push(
            "policy: the old built-in deny for force-push and amend is in .govrun/policy.toml · remove [tiers] to use the built-in asks"
                .to_string(),
        );
    }
    if let Some((deny, ask, shape)) = p.unreachable_deny() {
        out.push(format!(
            "policy: rule {} denies {} but built-in rule {} asks first · move the deny above it",
            deny + 1,
            shape.label(),
            ask + 1
        ));
    }
    out
}

/// `govrun doctor`'s floor and auto-approve lines for a workspace's
/// policy: `floor: on · 7 block categories · 12 ask categories ·
/// acknowledged: <names or none>`, then `auto-approve: on|off`. A policy
/// that does not load acknowledges nothing (the harness refuses to start
/// on it; the policy line says why).
fn floor_doctor_lines(
    policy: &Result<govrun_govern::Policy, govrun_govern::PolicyError>,
    user: Option<bool>,
) -> Vec<String> {
    use govrun_govern::floor::{Category, Tier};
    let block = Category::ALL
        .iter()
        .filter(|c| c.tier() == Tier::Block)
        .count();
    let ask = Category::ALL.len() - block;
    let mut failed = None;
    let (acknowledged, auto) = match policy {
        Ok(p) => {
            let names: Vec<&str> = p.floor_acknowledged.iter().map(|c| c.name()).collect();
            let names = if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            };
            (names, p.auto_approve)
        }
        Err(e) => {
            let why = e.to_string();
            let why = why.lines().next().unwrap_or("").trim();
            let note = format!("the policy did not load: {why}");
            failed = Some(note.clone());
            (format!("none ({note})"), Some(false))
        }
    };
    let mut out = vec![format!(
        "floor: on · {block} block categories · {ask} ask categories · acknowledged: {acknowledged}"
    )];
    // What the repository proposes and the user has not confirmed.
    if let Ok(p) = policy
        && !p.repo_confirmed
    {
        if !p.repo_floor_acknowledged.is_empty() {
            let names: Vec<&str> = p.repo_floor_acknowledged.iter().map(|c| c.name()).collect();
            out.push(format!(
                "floor: repository acknowledges {} · proposed, not applied (/egress confirm)",
                names.join(", ")
            ));
        }
        if !p.repo_egress_allow.is_empty() {
            out.push(format!(
                "egress: repository allows {} · proposed, not applied (/egress confirm)",
                p.repo_egress_allow.join(", ")
            ));
        }
    }
    // The precedence the harness uses (`resolve_auto`), without the flags:
    // the user's off, the repository's policy, the user's on, on.
    let (on, from) = match (user, auto) {
        (Some(false), _) => (false, "govrun config auto"),
        (_, Some(on)) => (on, "policy [gate] auto_approve"),
        (Some(true), None) => (true, "govrun config auto"),
        (None, None) => (true, "default"),
    };
    if let Some(note) = failed {
        out.push(format!("auto-approve: off ({note})"));
        return out;
    }
    out.push(format!(
        "auto-approve: {} ({from}; --manual or --auto for one run)",
        on_off(on)
    ));
    out
}

/// A `govrun run` child's re-check of its own floor context (its
/// workspace, its policy's `[egress].allow` and `[floor] acknowledged`,
/// its resolved mode) against the one its parent passed in the
/// `GOVRUN_CHILD_*` variables. `Ok` when it is not a child. A policy that
/// does not load is left to the run, which reports it.
fn child_floor_check(
    cwd: &std::path::Path,
    parent_mode: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), govrun_govern::floor::Hit> {
    let policy = match govrun_native::wiring::load_policy(cwd) {
        Ok(p) => p,
        Err(_) => {
            // Still refuse a garbled grant.
            govrun_team::floor::ChildFloor::from_env(env)?;
            return Ok(());
        }
    };
    let own_mode = govrun_govern::Mode::resolve(false, &policy);
    let mode = govrun_native::wiring::child_mode(parent_mode, own_mode);
    let own = govrun_team::floor::ChildFloor::of(mode, &policy, cwd);
    govrun_team::floor::recheck(env, &own)
}

/// Runs the child, a panic becoming an error (the cost guard still
/// writes the spend).
fn run_caught(f: impl FnOnce() -> Result<(String, u64), String>) -> Result<(String, u64), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err("the child panicked".to_string()))
}

/// Writes the child's spend to the cost file when dropped: on success,
/// an error, a budget stop or a panic alike. Zero when nothing was spent.
struct CostGuard {
    path: Option<std::path::PathBuf>,
    spent: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for CostGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let cost = self.spent.load(std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = std::fs::write(path, format!("{cost}\n")) {
                errln!("error: cost file: {e}");
            }
        }
    }
}

/// Prints only the answer; the exit code.
fn finish_child(result: Result<(String, u64), String>) -> ExitCode {
    match result {
        Ok((answer, _)) => {
            outln!("{answer}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            errln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

/// `govrun agents`' member table: the newest session's separate-session
/// children (`.govrun/sessions/<session>.<name>.jsonl`).
fn member_lines(ws: &std::path::Path) -> Vec<String> {
    let all = govrun_native::session::list(ws);
    let Some(newest) = all.iter().find(|s| !s.id.contains('.')) else {
        return Vec::new();
    };
    let prefix = format!("{}.", newest.id);
    let rows: Vec<String> = all
        .iter()
        .filter_map(|s| {
            s.id.strip_prefix(&prefix).map(|name| {
                format!(
                    "  {name:<16} {} turns · {}",
                    s.turns,
                    govrun_tui::sanitize(&s.first.chars().take(60).collect::<String>())
                )
            })
        })
        .collect();
    if rows.is_empty() {
        return Vec::new();
    }
    std::iter::once(format!(
        "members of session {}",
        govrun_native::session::short_id(&newest.id)
    ))
    .chain(rows)
    .collect()
}

/// The (id, version) pairs the welcome screen lists.
fn welcome_engines(detected: &[Detected]) -> Vec<(String, Option<String>)> {
    detected
        .iter()
        .map(|d| (d.id.as_str().to_string(), d.version.clone()))
        .collect()
}

/// `doctor`'s first lines: the brand line, the version (bare), the mascot
/// line, then [`govrun_tui::FONT_LINE`] when `term_program` is Apple
/// Terminal.
fn doctor_head(version: &str, mascot_line: &str, term_program: Option<&str>) -> Vec<String> {
    let mut lines = vec![
        govrun_tui::brand_line(),
        format!("version: {}", govrun_tui::sanitize(version)),
        mascot_line.to_string(),
    ];
    lines.extend(govrun_tui::font_line(term_program).map(str::to_string));
    lines
}

fn cmd_doctor(launcher: bool, fix: bool) {
    let cfg = load_config();
    // Engine detection is the launcher's; with it off, only the app.
    let (connection, detected) = startup(&cfg, launcher);
    // The brand line, the version, the mascot, and the font line under
    // Apple Terminal; the engine and app lines below carry the detail.
    let term_program = std::env::var("TERM_PROGRAM").ok();
    for line in doctor_head(
        env!("CARGO_PKG_VERSION"),
        &govrun_tui::render_mascot_line(),
        term_program.as_deref(),
    ) {
        outln!("{line}");
    }

    match Config::path() {
        Some(path) => {
            let exists = path.exists();
            outln!(
                "config: {} ({})",
                path.display(),
                if exists {
                    "exists"
                } else {
                    "not found, using defaults"
                }
            );
        }
        None => outln!("config: could not determine config directory, using defaults"),
    }
    // A `GOVRUN_HOME` that was set but ignored, and why; nothing otherwise.
    if let Some(problem) = govrun_core::paths::home_problem() {
        outln!("home: {problem} · use an absolute folder outside the workspace");
    }
    // The audit folder: nothing starts while it cannot take a record.
    outln!("{}", audit_doctor_line());
    // Hooks and MCP servers: yours, and this repository's once approved.
    if let Ok(ws) = std::env::current_dir() {
        let policy = govrun_govern::Policy::load(&ws).unwrap_or_default();
        let user = govrun_core::ext::UserExtensions::load();
        for l in ext_cli::doctor_lines(&user, &policy, &ws) {
            outln!("{l}");
        }
    }

    match &connection {
        Connection::Connected(client) => {
            outln!("app: connected ({})", client.base_url());
        }
        Connection::NotConnected => {
            outln!("app: not connected: detection off");
        }
    }
    if let Some(w) = connection.warning() {
        outln!("app: warning: {w}");
    }

    let cwd = std::env::current_dir().unwrap_or_default();
    // The safety floor (no off switch) and auto-approve, as this
    // workspace's policy sets them.
    let loaded = govrun_govern::Policy::load_for_user(&cwd);
    for l in floor_doctor_lines(&loaded, govrun_core::config::user_auto_approve()) {
        outln!("{l}");
    }
    for l in rule_doctor_lines(&loaded) {
        outln!("{l}");
    }
    // Web search, as the user config sets it (on by default; the key's
    // presence only, never its value).
    outln!(
        "{}",
        govrun_core::config::search_doctor_line(&govrun_core::config::search_settings(), &|k| {
            std::env::var_os(k).is_some_and(|v| !v.is_empty())
        },)
    );
    // Keyless with no search MCP server: say what it covers.
    if matches!(
        govrun_core::config::search_settings(),
        Ok(Some(s)) if s.provider == govrun_core::config::SearchProvider::Keyless
    ) {
        let user = govrun_core::ext::UserExtensions::load();
        let policy = govrun_govern::Policy::load(&cwd).unwrap_or_default();
        let has_search = govrun_native::extensions::mcp_entries(&user, &policy, &cwd)
            .iter()
            .any(|e| {
                e.name.contains("search")
                    && e.origin.active()
                    && e.def.enabled
                    && !(e.origin != govrun_core::ext::Origin::User
                        && user.is_disabled(&e.name, &cwd))
            });
        if !has_search {
            outln!("{}", govrun_core::config::KEYLESS_SEARCH_LINE);
        }
    }
    // The configured key variable (the user's `[model] key_env`), else
    // the provider's default.
    let choice = govrun_native::setup::Choice::load(&cwd);
    let var = choice
        .key_var()
        .unwrap_or_else(|| "ANTHROPIC_API_KEY".to_string());
    let key = std::env::var(&var).ok();
    for l in native_doctor_lines(
        &var,
        key.as_deref(),
        govrun_native::wiring::default_window(&cwd),
    ) {
        outln!("{l}");
    }
    for w in &choice.warnings {
        outln!("warning: {w}");
    }
    if let Some(w) = govrun_core::config::creatures_warning() {
        outln!("warning: {w}");
    }
    // Wrapped between words, so no terminal breaks one mid-word.
    for l in doctor::harness_lines(&cwd) {
        for piece in doctor::wrap(&l, doctor::WRAP) {
            outln!("{piece}");
        }
    }
    outln!("{}", doctor::lsp_line(None));
    // What is wrong with the brief, if anything: parse errors, dropped
    // commands, unknown sections, the check-first setting.
    for p in govrun_agent::sense::brief_problems(&cwd) {
        outln!("brief: {p}");
    }
    // The session sockets: the live ones, and stale ones removed.
    // Read only: doctor never creates or chmods the audit folder.
    let candidates: Vec<Uuid> = audit_dir_in_force()
        .0
        .filter(|d| d.is_dir())
        .and_then(|d| LocalAudit::existing(d).list_tasks().ok())
        .unwrap_or_default();
    for l in attach::doctor_lines(
        govrun_engines::screens::socket_dir().as_deref(),
        fix,
        &candidates,
    ) {
        outln!("{l}");
    }
    // A reachable local server: how many models it has installed (asked
    // within the same short probe; 0 when it does not say in time).
    for l in provider_doctor_lines(&|k| std::env::var(k).ok(), |_| {
        // An Ollama host outside the pin ([egress].allow) is never asked.
        let ollama = govrun_native::wiring::ollama_config().ok()?;
        govrun_native::setup::ollama_reachable_within(Duration::from_millis(50)).then(|| {
            govrun_provider::ollama::installed_blocking(
                &ollama,
                govrun_provider::ollama::LIST_PROBE,
            )
            .len()
        })
    }) {
        outln!("{l}");
    }
    // The data folder (audit, tasks), `GOVRUN_HOME` when set.
    outln!(
        "data: {}",
        govrun_core::paths::data_dir().map_or_else(
            || "could not determine the data folder".to_string(),
            |d| d.display().to_string()
        )
    );
    // `[launcher] enabled`: off by default; on, the launcher and the
    // other engines.
    let text = read_config_text();
    let open = launcher_open(std::env::var("GOVRUN_LAUNCHER").ok().as_deref(), &text);
    outln!("{}", launcher_doctor_line(open, &text));
    let font_note = doctor_font_note(term_program.as_deref());
    if !launcher {
        font_note.iter().for_each(|l| outln!("{l}"));
        return;
    }
    outln!("engine {}: built in", EngineId::Native.as_str());
    for engine in govrun_engines::all() {
        match detected.iter().find(|d| d.id == engine.id()) {
            Some(d) => {
                let version = d.version.clone().unwrap_or_else(|| "unknown".to_string());
                outln!(
                    "engine {}: detected at {} ({})",
                    engine.id().as_str(),
                    d.path.display(),
                    version
                );
            }
            None => outln!("engine {}: not detected", engine.id().as_str()),
        }
    }
    // The form's last chip, in the same order.
    outln!("engine auto: picks the engine from the model");
    outln!("{ENGINE_CONFIG_NOTE}");
    font_note.iter().for_each(|l| outln!("{l}"));
}

/// `doctor`'s closing font line: [`FONT_NOTE`], unless [`doctor_head`]
/// already printed a font line (Apple Terminal), so it shows once.
fn doctor_font_note(term_program: Option<&str>) -> Option<&'static str> {
    govrun_tui::font_line(term_program)
        .is_none()
        .then_some(FONT_NOTE)
}

/// The last `doctor` line: the glyphs the view draws, so a box in place of
/// any of them points at the font.
const FONT_NOTE: &str = "font: block glyphs ▀▄▌▐▖▗▘▝ tab ▎ dots ●◐○ ✓✗⚑ (if any box shows, switch to JetBrains Mono or Iosevka)";

/// Discovers the app and detects engines in parallel. If that takes longer
/// than [`INDICATOR_DELAY`], the working mascot is shown until both finish
/// and is cleared before this returns, so nothing else writes to stdout
/// while it animates.
fn startup(cfg: &Config, engines: bool) -> (Connection, Vec<Detected>) {
    std::thread::scope(|s| {
        let app = s.spawn(|| AppClient::discover(&cfg.app));
        let engines = s.spawn(move || {
            if engines {
                govrun_engines::detect_all()
            } else {
                Vec::new()
            }
        });
        let started = Instant::now();
        let mut indicator: Option<Animator> = None;
        while !(app.is_finished() && engines.is_finished()) {
            if indicator.is_none()
                && started.elapsed() >= INDICATOR_DELAY
                && govrun_mascot::color_enabled()
            {
                indicator = Some(Animator::start(Mood::Working));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(a) = indicator {
            a.stop_and_clear();
        }
        (
            app.join().unwrap_or(Connection::NotConnected),
            engines.join().unwrap_or_default(),
        )
    })
}

/// Picks the engine for a run from the detected set.
fn select_engine(
    detected: &[Detected],
    engine: Option<&str>,
    model: &str,
) -> Result<Detected, String> {
    match engine.filter(|e| !e.eq_ignore_ascii_case("auto")) {
        Some(engine_str) => {
            let id = EngineId::from_str(engine_str)
                .map_err(|_| format!("unknown engine '{engine_str}'"))?;
            if id == EngineId::Native {
                // govrun runs itself; the launch puts the binary in argv.
                return Ok(Detected {
                    id,
                    path: std::path::PathBuf::new(),
                    version: Some(env!("CARGO_PKG_VERSION").to_string()),
                });
            }
            detected
                .iter()
                .find(|d| d.id == id)
                .cloned()
                .ok_or_else(|| format!("engine '{engine_str}' was not detected on PATH"))
        }
        None => govrun_engines::pick(detected, model)
            .ok_or_else(|| format!("no launched engine on PATH supports model '{model}'")),
    }
}

/// The model for a run: `--model`, or the native harness's default when
/// `--engine govrun` is given without one.
fn native_model(cli: &LaunchArgs) -> Option<String> {
    cli.model.clone().or_else(|| {
        cli.engine
            .as_deref()
            .is_some_and(|e| EngineId::from_str(e) == Ok(EngineId::Native))
            .then(|| govrun_core::NATIVE_DEFAULT_MODEL.to_string())
    })
}

/// The launcher's refusal when a real terminal is below the view's floor:
/// said once, instead of the bare `launch --help`.
fn too_small_note(cols: u16, rows: u16) -> String {
    format!(
        "the launcher needs a window of at least {}x{} (this one is {cols}x{rows}) \u{b7} the harness runs from 40x12: govrun",
        govrun_view::FLOOR_COLS,
        govrun_view::FLOOR_ROWS
    )
}

/// `Some(note)` when this is an interactive launch on a terminal too small
/// for the view.
fn launch_too_small(cli: &LaunchArgs) -> Option<String> {
    if cli.non_interactive
        || cli.plain
        || !std::io::stdout().is_terminal()
        || !std::io::stdin().is_terminal()
    {
        return None;
    }
    govrun_mascot::terminal_size()
        .filter(|&(c, r)| !govrun_view::fits(c, r))
        .map(|(c, r)| too_small_note(c, r))
}

/// True when the full-screen view can take this run: a terminal on both
/// ends, no `--non-interactive` or `--plain`, and at least the view's
/// floor ([`govrun_view::FLOOR_COLS`] x [`govrun_view::FLOOR_ROWS`]).
fn view_eligible(cli: &LaunchArgs) -> bool {
    !cli.non_interactive
        && !cli.plain
        && std::io::stdout().is_terminal()
        && std::io::stdin().is_terminal()
        && govrun_mascot::terminal_size().is_some_and(|(c, r)| govrun_view::fits(c, r))
}

/// Runs the full-screen view. `None` when the terminal turned out too small,
/// so the caller falls back to the plain path.
fn cmd_view(cli: &LaunchArgs, others: bool) -> Option<ExitCode> {
    let prompt = cli.prompt.join(" ");
    let model = native_model(cli);
    if model.is_none() && !prompt.is_empty() {
        errln!("error: --model is required to run a prompt");
        return Some(ExitCode::from(2));
    }
    let first_run = Config::path().is_some_and(|p| !p.exists());
    let cfg = load_config();
    let (connection, detected) = startup(&cfg, others);
    if first_run {
        let _ = cfg.save();
    }

    let initial = match &model {
        Some(model) => match select_engine(&detected, cli.engine.as_deref(), model) {
            Ok(d) => Some(govrun_view::LaunchSpec {
                detected: d,
                model: model.clone(),
                prompt: (!prompt.is_empty()).then_some(prompt),
                name: govrun_core::given_agent_name(cli.name.as_deref()),
                args: Vec::new(),
                setup: false,
            }),
            Err(e) => {
                errln!("error: {e}");
                return Some(ExitCode::from(2));
            }
        },
        None => None,
    };

    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return Some(ExitCode::from(2));
        }
    };
    let Some(data_dir) = govrun_core::paths::data_dir() else {
        errln!("error: could not determine local data directory");
        return Some(ExitCode::from(2));
    };
    let govrun_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not resolve the govrun binary: {e}");
            return Some(ExitCode::from(2));
        }
    };
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return Some(ExitCode::from(2));
        }
    };
    if let Some(w) = connection.warning() {
        errln!("app: warning: {w}");
    }
    let cwd_for_policy = cwd.clone();
    let ctx = govrun_view::ViewContext {
        version: env!("CARGO_PKG_VERSION").to_string(),
        link: Some(AppLink::live(connection.clone(), &cfg.app)),
        connection,
        detected,
        cwd,
        data_dir,
        govrun_bin,
        enforce: govrun_native::wiring::native_enforced(cli.enforce, &cwd_for_policy),
        auto_approve: cli.auto,
        manual_approve: cli.manual,
        audit,
        color: color_enabled(),
        opened: govrun_view::Opened::Launch,
        other_engines: others,
        no_auto: cli.no_auto,
        governance_open: governance_open(&read_config_text()),
        rail_width: launcher_widths(&read_config_text()).0,
        governance_width: launcher_widths(&read_config_text()).1,
        save_widths: Some(save_launcher_widths),
        release: None,
    };
    match govrun_view::run(ctx, initial) {
        Ok(code) => Some(exit_code(code)),
        Err(govrun_view::ViewError::TooSmall { .. }) => None,
        Err(e) => {
            errln!("error: {e}");
            Some(ExitCode::from(2))
        }
    }
}

/// A child's exit code as this process's exit code. Windows exit codes are
/// 32 bits (an NTSTATUS crash code, say); they pass through whole rather
/// than collapse to 1.
fn exit_code(code: i32) -> ExitCode {
    #[cfg(windows)]
    if u8::try_from(code).is_err() {
        std::process::exit(code);
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn cmd_run(cli: LaunchArgs, others: bool) -> ExitCode {
    let Some(model) = native_model(&cli) else {
        errln!("error: --model is required to run a prompt");
        return ExitCode::from(2);
    };
    let prompt = cli.prompt.join(" ");

    let first_run = Config::path().is_some_and(|p| !p.exists()) && std::io::stdout().is_terminal();
    let cfg = load_config();

    // The indicator is cleared inside `startup`, before anything below
    // writes to stdout or the PTY attaches.
    let (connection, all_detected) = startup(&cfg, others);

    if first_run {
        outln!(
            "{}",
            render_welcome(
                env!("CARGO_PKG_VERSION"),
                &welcome_engines(&all_detected),
                connection.is_connected(),
                color_enabled(),
            )
        );
        outln!();
        let _ = cfg.save();
    }

    let detected = match select_engine(&all_detected, cli.engine.as_deref(), &model) {
        Ok(d) => d,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    let task_id = Uuid::new_v4();
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    let Some(data_dir) = govrun_core::paths::data_dir() else {
        errln!("error: could not determine local data directory");
        return ExitCode::from(2);
    };
    let govrun_bin = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            errln!("error: could not resolve the govrun binary: {e}");
            return ExitCode::from(2);
        }
    };
    let audit = match audit_ready() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    let mut extra_env = connection
        .client()
        .map(|c| {
            vec![(
                govrun_app::APP_URL_ENV.to_string(),
                c.base_url().to_string(),
            )]
        })
        .unwrap_or_default();
    let native = detected.id == EngineId::Native;
    let native_enforce = native && govrun_native::wiring::native_enforced(cli.enforce, &cwd);
    if native {
        extra_env.push((
            "GOVRUN_AUDIT_DIR".to_string(),
            audit.dir().display().to_string(),
        ));
        if cli.auto || cli.manual {
            let on = if cli.manual { "0" } else { "1" };
            extra_env.push((govrun_view::AUTO_APPROVE_ENV.to_string(), on.to_string()));
            extra_env.push((govrun_view::HOSTED_HINT_ENV.to_string(), "1".to_string()));
        }
    }
    let agent_name = govrun_core::given_agent_name(cli.name.as_deref()).unwrap_or_else(|| {
        govrun_core::default_agent_name(Some(&prompt), &cwd.display().to_string())
    });
    let req = LaunchRequest {
        task_id,
        cwd: cwd.clone(),
        model: Some(model.clone()),
        prompt: (!prompt.is_empty()).then(|| prompt.clone()),
        govrun_bin,
        task_dir: data_dir.join("tasks").join(task_id.to_string()),
        non_interactive: cli.non_interactive,
        engines_dir: data_dir.join("engines"),
        user_config: govrun_engines::UserConfigSources::from_env(),
        extra_env,
        name: Some(agent_name.clone()),
        enforce: native_enforce,
    };
    let launch = match govrun_engines::build_launch(&detected, &req) {
        Ok(l) => l,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    let connected = connection.is_connected();
    let rules = connection
        .client()
        .and_then(|c| c.rule_count(&task_id.to_string()))
        .map(|n| n as u32);
    let observer = Observer::new(task_id, audit.clone(), connection);
    observer.emit(EventKind::TaskStarted {
        engine: detected.id,
        model: model.clone(),
        cwd: cwd.display().to_string(),
        pid: Some(std::process::id()),
        enforced: Some(if native {
            native_enforce
        } else {
            connected && !govrun_engines::launch_guarded(&launch)
        }),
        rules,
        name: Some(agent_name),
        session: None,
        continues: None,
    });

    let status = Status {
        engine: detected.id,
        visibility: launch.visibility,
        model: model.clone(),
        spend_usd: 0.0,
        last_verdict: None,
        open_flags: 0,
        connected,
    };
    // Printed before the PTY attaches; nothing else writes to the terminal
    // while the child owns it.
    for notice in &launch.notices {
        errln!("{notice}");
    }
    outln!("{}", render_status(&status));
    let _ = std::io::stdout().flush();

    let code = match govrun_engines::run_launch(&launch, &cwd) {
        Ok(c) => c,
        Err(e) => {
            errln!("error: {e}");
            1
        }
    };

    observer.finish(code, RUN_FLUSH);

    let events = audit.read_task(task_id).unwrap_or_default();
    let audit_path = audit.task_file(task_id);
    outln!();
    outln!(
        "{}",
        render_finished(
            &events,
            task_id,
            detected.id,
            govrun_tui::zone_of(&events),
            code,
            &audit_path.display().to_string(),
            color_enabled()
        )
    );
    exit_code(code)
}

/// The fewest hex characters a short agent id may have.
const TASK_PREFIX_MIN: usize = 8;

/// The task `task` names among `ids`: a full id, or a unique prefix of at
/// least [`TASK_PREFIX_MIN`] hex characters (the short id the exit line
/// prints). An ambiguous prefix lists the ids it matches.
fn resolve_task_id(task: &str, ids: &[Uuid]) -> Result<Uuid, String> {
    if let Ok(id) = Uuid::parse_str(task) {
        return Ok(id);
    }
    let want: String = task
        .chars()
        .filter(|c| *c != '-')
        .collect::<String>()
        .to_ascii_lowercase();
    let shown = govrun_tui::sanitize(task);
    if want.len() < TASK_PREFIX_MIN || !want.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid agent id '{shown}' (a full id, or {TASK_PREFIX_MIN} or more of its first hex characters)"
        ));
    }
    let mut hits: Vec<Uuid> = ids
        .iter()
        .filter(|id| id.simple().to_string().starts_with(&want))
        .copied()
        .collect();
    hits.sort();
    hits.dedup();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("no agent starts with '{shown}'")),
        many => Err(format!(
            "agent id '{shown}' matches {} agents: {}",
            many.len(),
            many.iter()
                .map(Uuid::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The agent named `name` among `named` (id, recorded name, start time):
/// the newest one when several share the name, with how many did.
fn resolve_task_name(
    name: &str,
    named: &[(Uuid, String, Option<chrono::DateTime<chrono::Utc>>)],
) -> Option<(Uuid, usize)> {
    let want = name.trim();
    let hits: Vec<_> = named
        .iter()
        .filter(|(_, n, _)| n == want || n.eq_ignore_ascii_case(want))
        .collect();
    hits.iter()
        .max_by_key(|(_, _, at)| *at)
        .map(|(id, _, _)| (*id, hits.len()))
}

/// Reads a task's events from the default audit log. `task` is an agent
/// id (full, or a unique prefix) or an agent's name.
fn read_task_events(task: &str) -> Result<(Uuid, Vec<Event>), String> {
    let audit = open_audit_in_force()?;
    let ids = if Uuid::parse_str(task).is_ok() {
        Vec::new()
    } else {
        audit
            .list_tasks()
            .map_err(|e| format!("listing agents: {e}"))?
    };
    let task_id = match resolve_task_id(task, &ids) {
        Ok(id) => id,
        Err(by_id) => {
            let named: Vec<_> = ids
                .iter()
                .filter_map(|id| {
                    let events = audit.read_task(*id).ok()?;
                    let name = govrun_core::recorded_name(&events)?;
                    let at = events.iter().find_map(|e| match e.kind {
                        EventKind::TaskStarted { .. } => Some(e.at),
                        _ => None,
                    });
                    Some((*id, name, at))
                })
                .collect();
            match resolve_task_name(task, &named) {
                Some((id, n)) => {
                    if n > 1 {
                        errln!(
                            "note: {n} agents are named '{}'; showing the newest ({id})",
                            govrun_tui::sanitize(task.trim())
                        );
                    }
                    id
                }
                None if by_id.starts_with("invalid agent id") => {
                    return Err(format!(
                        "no agent named '{}' (an agent name, a full id, or {TASK_PREFIX_MIN} or more of its first hex characters)",
                        govrun_tui::sanitize(task)
                    ));
                }
                None => return Err(by_id),
            }
        }
    };
    let read = audit
        .read_task_counted(task_id)
        .map_err(|e| format!("reading agent {task_id}: {e}"))?;
    // Damaged or newer rows are skipped, never the whole agent: say how many.
    if let Some(note) = read.note() {
        errln!("note: {note} skipped in agent {task_id}");
    }
    let events = read.events;
    if events.is_empty() {
        return Err(format!("no events recorded for agent {task_id}"));
    }
    Ok((task_id, events))
}

/// The engine a task was launched with, from its `TaskStarted` event.
fn task_started(events: &[Event]) -> Option<(EngineId, String)> {
    events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { engine, model, .. } => Some((*engine, model.clone())),
        _ => None,
    })
}

/// `govrun audit verify <agent | --all> [--head <hex>]`: one line per
/// agent, `<id> · <rows> rows · intact · head <64 hex>` (or `unchained`,
/// or `broken at row N: <why>`); with `--head`, also the row the noted
/// head names. Every agent is checked: exit 2 when any had no readable
/// audit file (or a noted head was given wrong), else 1 when any chain is
/// broken or the noted head names no row, else 0.
fn cmd_audit_verify(task: Option<&str>, all: bool, head: Option<&str>) -> ExitCode {
    let noted = match head.map(govrun_audit::parse_noted_head).transpose() {
        Ok(n) => n,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let audit = match open_audit_in_force() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let listed = match audit.list_tasks() {
        Ok(ids) => ids,
        Err(e) => {
            errln!("error: listing agents: {e}");
            return ExitCode::from(2);
        }
    };
    let ids = match (task, all) {
        (Some(t), false) => match resolve_task_id(t, &listed) {
            Ok(id) => vec![id],
            Err(e) => {
                errln!("error: {e}");
                return ExitCode::from(2);
            }
        },
        _ => {
            // One file can be listed under two spellings of its id.
            let mut ids = listed;
            ids.sort();
            ids.dedup();
            ids
        }
    };
    let (mut unreadable, mut failed) = (false, false);
    for id in ids {
        match audit.verify_task_noted(id, noted.as_deref()) {
            Ok(r) => {
                let mut line = format!("{id} · {} rows · {}", r.rows, r.status());
                if noted.is_some() {
                    match r.noted_row {
                        Some(n) => line.push_str(&format!(" · noted head is row {n}")),
                        None => {
                            line.push_str(" · noted head is no row of this chain");
                            failed = true;
                        }
                    }
                }
                outln!("{line}");
                if matches!(r.state, govrun_audit::ChainState::Broken { .. }) {
                    failed = true;
                }
            }
            Err(govrun_core::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                errln!("error: {id}: no audit file for this agent");
                unreadable = true;
            }
            Err(e) => {
                errln!("error: {id}: the audit file could not be read: {e}");
                unreadable = true;
            }
        }
    }
    if unreadable {
        ExitCode::from(2)
    } else if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `govrun receipt <session|last>`: a past session's receipt, from its
/// audit and session log.
fn cmd_receipt(which: &str) -> ExitCode {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            errln!("error: could not read the current directory: {e}");
            return ExitCode::from(2);
        }
    };
    let audit = match open_audit_in_force() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    match govrun_native::receipt::cli_lines(&cwd, &audit, which) {
        Ok(lines) => {
            for l in lines {
                outln!("{l}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            errln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

fn cmd_task_view(task: &str, summary: bool) -> ExitCode {
    let (task_id, events) = match read_task_events(task) {
        Ok(r) => r,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let color = color_enabled();
    if summary {
        let engine = task_started(&events).map_or(EngineId::ClaudeCode, |(e, _)| e);
        // The same status `govrun tasks` prints: the finish reason, else
        // liveness of the launcher and the orphan rule.
        let pid = events.iter().find_map(|e| match &e.kind {
            EventKind::TaskStarted { pid, .. } => *pid,
            _ => None,
        });
        let quiet = open_audit_in_force()
            .ok()
            .and_then(|a| std::fs::metadata(a.task_file(task_id)).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok());
        let status = task_status(&events, pid, quiet);
        outln!(
            "{}",
            report::render_summary_with(
                &events,
                engine,
                govrun_tui::zone_of(&events),
                status,
                session_facts(task_id, &events),
                color
            )
        );
        // `/goal`: how each goal ended, its turns and its spend.
        for l in govrun_native::goal::summary_lines(&events) {
            outln!("{l}");
        }
        // The chain line the receipt prints too.
        if let Some(line) = open_audit_in_force()
            .ok()
            .and_then(|a| a.verify_task(task_id).ok())
            .map(|r| r.chain_line(govrun_audit::HEAD_FULL))
        {
            outln!("{line}");
        }
    } else {
        outln!("{}", render_flags(&events, color));
        for l in report::floor_lines(&events) {
            outln!("{l}");
        }
    }
    ExitCode::SUCCESS
}

/// `govrun summary --month`: the `Saved` rows of this machine's audit
/// files this month, summed by source.
fn cmd_month_summary() -> ExitCode {
    let audit = match open_audit_in_force() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let since = govrun_native::month::month_start(chrono::Local::now());
    let m = govrun_native::month::month_totals(audit.dir(), since, None);
    for l in govrun_native::month::summary_lines(&m) {
        outln!("{l}");
    }
    ExitCode::SUCCESS
}

/// What `summary` reads beside the audit: the session's turns from its
/// log in the agent's workspace, and whether that workspace has a policy
/// file.
fn session_facts(task_id: Uuid, events: &[Event]) -> report::SessionFacts {
    let Some(cwd) = events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { cwd, .. } => Some(std::path::PathBuf::from(cwd)),
        _ => None,
    }) else {
        return report::SessionFacts::default();
    };
    let id = task_id.to_string();
    // The subagents' own rows, at any depth (their spend is on their tasks).
    let audit = open_audit_in_force().ok();
    let read = |child: Uuid| {
        audit
            .as_ref()
            .and_then(|a| a.read_task(child).ok())
            .unwrap_or_default()
    };
    let children = govrun_core::subspend::subagent_rows(events, &read);
    let children_micro_usd = children
        .iter()
        .map(|c| (c.usd * 1_000_000.0).round() as u64)
        .sum();
    report::SessionFacts {
        children_micro_usd,
        children: children.len() as u32,
        turns: govrun_native::session::list(&cwd)
            .into_iter()
            .find(|s| s.id == id)
            .map(|s| s.turns),
        policy: cwd.join(".govrun").join("policy.toml").is_file(),
    }
}

/// The widest NAME column `govrun agents` prints; longer names end in `…`.
const NAME_COL: usize = 24;

/// `name` fitted to [`NAME_COL`] columns, ending in `…` when cut.
fn name_cell(name: &str) -> String {
    let name = govrun_tui::sanitize(name);
    if name.chars().count() <= NAME_COL {
        return name;
    }
    let mut cut: String = name.chars().take(NAME_COL - 1).collect();
    cut = cut.trim_end().to_string();
    cut.push('…');
    cut
}

fn cmd_agents(limit: usize) -> ExitCode {
    let audit = match open_audit_in_force() {
        Ok(a) => a,
        Err(e) => {
            errln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let ids = match audit.list_tasks() {
        Ok(ids) => ids,
        Err(e) => {
            errln!("error: listing agents: {e}");
            return ExitCode::from(2);
        }
    };
    let mut rows = Vec::new();
    for id in ids {
        // A corrupt or unreadable file still lists the task, with `-` fields.
        let events = audit.read_task(id).unwrap_or_default();
        let first = events.first();
        let (engine, model, pid) = match first.map(|f| &f.kind) {
            Some(EventKind::TaskStarted {
                engine, model, pid, ..
            }) => (
                engine.as_str().to_string(),
                govrun_tui::sanitize(model),
                *pid,
            ),
            _ => ("-".to_string(), "-".to_string(), None),
        };
        let quiet = std::fs::metadata(audit.task_file(id))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        let zone = govrun_tui::zone_of(&events);
        let name = govrun_core::recorded_name(&events).unwrap_or_else(|| "-".to_string());
        let status = if events.is_empty() {
            "-"
        } else {
            task_status(&events, pid, quiet)
        };
        rows.push((
            name_cell(&name),
            first.map(|f| f.at),
            id,
            engine,
            model,
            status,
            zone,
            report::counts_text(&events, zone),
            report::spend_text(&events),
        ));
    }
    if rows.is_empty() {
        outln!("no agents recorded");
        return ExitCode::SUCCESS;
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    let more = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    let mut out = std::io::stdout().lock();
    let mut write = || -> std::io::Result<()> {
        writeln!(out, "{}", agents_header())?;
        for (name, at, id, engine, model, status, zone, calls, spend) in &rows {
            let at = at.map_or_else(
                || "-".to_string(),
                |t| {
                    t.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S %Z")
                        .to_string()
                },
            );
            writeln!(
                out,
                "{}",
                agents_row(&[
                    name,
                    &at,
                    &id.to_string(),
                    engine,
                    status,
                    zone,
                    calls,
                    spend,
                    model
                ])
            )?;
        }
        if more > 0 {
            writeln!(out, "… {more} more (govrun agents -n {})", limit + more)?;
        }
        out.flush()
    };
    match write() {
        // A reader that stopped early (`govrun tasks | head`) is not an
        // error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            errln!("error: {e}");
            ExitCode::from(1)
        }
        Ok(()) => ExitCode::SUCCESS,
    }
}

/// The `govrun agents` columns and their widths; the last is unpadded.
const AGENT_COLUMNS: [(&str, usize); 9] = [
    ("NAME", NAME_COL),
    ("STARTED", 26),
    ("AGENT", 36),
    ("ENGINE", 12),
    ("STATUS", 16),
    ("GOVERNANCE", 12),
    // `12 checked · 3 blocked` fits.
    ("TOOLS", 22),
    ("SPEND", 9),
    ("MODEL", 0),
];

/// The `govrun agents` header row.
fn agents_header() -> String {
    let names: Vec<&str> = AGENT_COLUMNS.iter().map(|(n, _)| *n).collect();
    agents_row(&names)
}

/// One `govrun agents` row: each cell padded to its column, two spaces
/// apart, the name first.
fn agents_row(cells: &[&str]) -> String {
    let mut out = String::new();
    for (i, ((_, w), cell)) in AGENT_COLUMNS.iter().zip(cells).enumerate() {
        if i > 0 {
            out.push_str("  ");
        }
        if *w == 0 {
            out.push_str(cell);
        } else {
            out.push_str(&pad_cols(cell, *w));
        }
    }
    out.trim_end().to_string()
}

/// `s` padded with spaces to `cols` display columns.
fn pad_cols(s: &str, cols: usize) -> String {
    let w = unicode_width::UnicodeWidthStr::width(s);
    format!("{s}{}", " ".repeat(cols.saturating_sub(w)))
}

/// How long a task without a launcher pid may write nothing before it
/// counts as orphaned.
const ORPHAN_QUIET: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The state word of a recorded task, from the same set the view uses:
/// its finish reason once one is recorded; else active while its govrun
/// runs, orphaned once it is gone. A record without a launcher pid is
/// orphaned when its file has been quiet (`quiet`) past ten minutes.
fn task_status(
    events: &[govrun_core::Event],
    pid: Option<u32>,
    quiet: Option<std::time::Duration>,
) -> &'static str {
    if let Some(reason) = govrun_core::FinishReason::of(events) {
        return reason.as_str();
    }
    match pid.map(govrun_engines::process_alive) {
        Some(Some(false)) => "orphaned",
        Some(_) => "active",
        None if quiet.is_some_and(|q| q >= ORPHAN_QUIET) => "orphaned",
        None => "active",
    }
}

/// Tool-permission verdicts from the SecureVector app, through the task's
/// observer.
struct AppVerdicts(Observer);

impl VerdictSource for AppVerdicts {
    fn verdict(
        &self,
        tool: &str,
        tool_input: &serde_json::Value,
        session_id: &str,
    ) -> Option<(VerdictKind, Option<String>)> {
        self.0.verdict(tool, tool_input, session_id)
    }

    fn verdict_outcome(
        &self,
        tool: &str,
        _tool_input: &serde_json::Value,
        session_id: &str,
    ) -> govrun_core::VerdictOutcome {
        self.0.verdict_outcome(tool, session_id)
    }
}

/// The task a relay call belongs to: `--task` when given (Claude Code's
/// per-task settings and tests pass it), else `GOVRUN_TASK_ID`, which the
/// launcher injects into the harness and its hook subprocesses inherit.
fn relay_task_id(task: Option<&str>, env_task: Option<&str>) -> Result<Uuid, String> {
    let raw = task
        .or(env_task)
        .ok_or("missing --task and GOVRUN_TASK_ID")?;
    Uuid::parse_str(raw).map_err(|_| "invalid task uuid".to_string())
}

fn cmd_hook_relay(engine: Option<&str>, task: Option<&str>) -> Result<(), String> {
    let engine = engine.ok_or("missing --engine")?;
    let engine = EngineId::from_str(engine)?;
    if engine == EngineId::Native {
        return Err("hook relay does not support the native harness".to_string());
    }
    let env_task = std::env::var("GOVRUN_TASK_ID").ok();
    let task_id = relay_task_id(task, env_task.as_deref())?;

    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("reading stdin: {e}"))?;
    let input = HookInput::parse_for(engine, &raw).ok_or("hook input is not valid hook JSON")?;
    let audit = open_audit_in_force().map_err(|e| {
        format!(
            "task {task_id} session {}: {e}",
            input.session_id.as_deref().unwrap_or("-")
        )
    })?;
    // Claude Code: read the user's own settings (never the project's). The
    // other engines: the launcher checked the user's config once and passed
    // the answer in GOVRUN_TASK_GUARD.
    let guard = match engine {
        EngineId::ClaudeCode => govrun_engines::guard_plugin_present(),
        _ => std::env::var("GOVRUN_TASK_GUARD").is_ok_and(|v| v == "1"),
    };

    // The launcher passes GOVRUN_APP_URL when it is connected, so no health
    // call is needed here; standalone this makes no network calls at all.
    let observer = Observer::new(task_id, audit, Connection::from_env());
    let mut sink = |kind: EventKind| {
        observer.emit(kind);
    };
    let out = if observer.connected() {
        let verdicts = AppVerdicts(observer.clone());
        govrun_engines::relay(engine, task_id, &input, &mut sink, &verdicts, guard)
    } else {
        govrun_engines::relay(engine, task_id, &input, &mut sink, &NoVerdicts, guard)
    };
    if let Some(out) = out {
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{out}");
    }
    observer.flush(if input.hook_event_name == "PreToolUse" {
        RELAY_FLUSH_DECISION
    } else {
        RELAY_FLUSH
    });
    Ok(())
}

/// The relay log is truncated once it grows past this size.
const RELAY_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Best-effort error log for the relay, which must never write to stderr in
/// a way that changes the harness's behavior.
fn log_relay_error(msg: &str) {
    let Some(dir) = govrun_core::paths::data_dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("relay.log");
    let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > RELAY_LOG_MAX_BYTES);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true);
    if too_big {
        opts.write(true).truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(mut f) = opts.open(&path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        let _ = writeln!(f, "{} {msg}", chrono::Utc::now().to_rfc3339());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn det(id: EngineId) -> Detected {
        Detected {
            id,
            path: PathBuf::from("/bin/x"),
            version: None,
        }
    }

    #[test]
    fn launch_below_the_floor_says_why() {
        let n = too_small_note(80, 24);
        assert!(
            n.starts_with("the launcher needs a window of at least 120x30 (this one is 80x24)"),
            "{n}"
        );
        assert!(n.ends_with("the harness runs from 40x12: govrun"), "{n}");
    }

    #[test]
    fn every_entry_point_opens_the_audit_folder_through_one_rule() {
        // No entry point picks the default folder on its own: all go
        // through `open_audit_in_force` (and `GOVRUN_AUDIT_DIR`).
        let src = include_str!("main.rs");
        let needle = ["LocalAudit::", "open_default("].concat();
        assert!(!src.contains(&needle), "an entry point skips the rule");
    }

    #[test]
    fn plain_govrun_drops_a_hosted_flag_the_shell_exported() {
        // A name of this test's own, so no other test reads it.
        let name = format!("GOVRUN_TEST_SCRUB_{}", std::process::id());
        // SAFETY: the variable is this test's own; std serializes its own
        // environment access, and no C code reads it.
        unsafe { std::env::set_var(&name, "1") };
        let var = |k: &str| std::env::var(k).ok();
        assert!(govrun_native::hosted_env(&|_| var(&name)));
        scrub_env(&name);
        assert!(!govrun_native::hosted_env(&|_| var(&name)));
        assert!(std::env::var_os(&name).is_none());
        // Unset already: nothing to do.
        scrub_env(&name);
        assert_eq!(govrun_view::HOSTED_ENV, "GOVRUN_HOSTED");
    }

    #[test]
    fn agents_resolve_by_name_newest_first() {
        use chrono::TimeZone;
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let at = |s| Some(chrono::Utc.timestamp_opt(s, 0).unwrap());
        let named = vec![
            (a, "lister".to_string(), at(100)),
            (b, "lister".to_string(), at(200)),
            (c, "greeter".to_string(), at(150)),
        ];
        assert_eq!(resolve_task_name("greeter", &named), Some((c, 1)));
        assert_eq!(resolve_task_name("Lister", &named), Some((b, 2)));
        assert_eq!(resolve_task_name("nobody", &named), None);
    }

    #[test]
    fn select_engine_forced_and_missing() {
        let found = [det(EngineId::Codex)];
        assert_eq!(
            select_engine(&found, Some("codex"), "gpt-5").unwrap().id,
            EngineId::Codex
        );
        assert!(select_engine(&found, Some("gemini"), "x").is_err());
        assert_eq!(
            select_engine(&found, Some("auto"), "gpt-5").unwrap().id,
            EngineId::Codex,
            "auto picks from the model, as the form's chip does"
        );
        assert!(select_engine(&found, Some("nope"), "x").is_err());
    }

    #[test]
    fn relay_task_id_prefers_flag_then_env() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_eq!(
            relay_task_id(Some(&a.to_string()), Some(&b.to_string())),
            Ok(a)
        );
        assert_eq!(relay_task_id(None, Some(&b.to_string())), Ok(b));
        assert!(relay_task_id(None, None).is_err());
        assert!(relay_task_id(None, Some("nope")).is_err());
    }

    #[test]
    fn short_task_ids_resolve_by_unique_prefix() {
        let a = Uuid::parse_str("03ca65ad-1111-4111-8111-111111111111").unwrap();
        let b = Uuid::parse_str("03ca65ae-2222-4222-8222-222222222222").unwrap();
        let c = Uuid::parse_str("03ca65ae-3333-4333-8333-333333333333").unwrap();
        let ids = [a, b, c];
        assert_eq!(resolve_task_id("03ca65ad", &ids), Ok(a));
        assert_eq!(resolve_task_id("03CA65AD-1", &ids), Ok(a));
        assert_eq!(resolve_task_id(&a.to_string(), &[]), Ok(a));
        let many = resolve_task_id("03ca65ae", &ids).unwrap_err();
        assert!(many.contains("matches 2 agents"), "{many}");
        assert!(many.contains(&b.to_string()) && many.contains(&c.to_string()));
        assert!(
            resolve_task_id("03ca65", &ids)
                .unwrap_err()
                .contains("invalid")
        );
        assert!(
            resolve_task_id("zzzzzzzz", &ids)
                .unwrap_err()
                .contains("invalid")
        );
        assert!(
            resolve_task_id("ffffffff", &ids)
                .unwrap_err()
                .contains("no agent starts with")
        );
    }

    #[test]
    fn agents_list_the_name_first() {
        let header = agents_header();
        assert!(header.starts_with("NAME "), "{header}");
        assert!(header.contains("  STARTED  ") && header.contains("  AGENT  "));
        assert!(!header.contains("TASK"), "{header}");
        let long = name_cell("refactor the billing module and its tests");
        assert_eq!(long.chars().count(), NAME_COL);
        assert!(long.ends_with('…'));
        let row = agents_row(&[
            &name_cell("fix login"),
            "2026-09-23 10:00:00 UTC",
            "03ca65ad-0000-0000-0000-000000000000",
            "opencode",
            "active",
            "observed",
            "1 recorded",
            "$0.0012",
            "opencode/big-pickle",
        ]);
        assert!(row.starts_with("fix login "), "{row}");
        // Every row lines up under the header.
        let at = |s: &str, word: &str| s[..s.find(word).unwrap()].chars().count();
        assert_eq!(at(&header, "STARTED"), at(&row, "2026-09-23"));
        assert_eq!(at(&header, "ENGINE"), at(&row, "opencode "));
        let wide = agents_row(&[
            &long,
            "-",
            "x",
            "codex",
            "failed",
            "enforced",
            "12 checked · 3 blocked",
            "$120.00",
            "-",
        ]);
        assert_eq!(at(&header, "STATUS"), at(&wide, "failed"));
        // The widest count and spend keep the columns after them in line.
        assert_eq!(at(&header, "SPEND"), at(&wide, "$120.00"));
        assert_eq!(at(&header, "SPEND"), at(&row, "$0.0012"));
        assert_eq!(at(&header, "MODEL"), at(&row, "opencode/big-pickle"));
    }

    /// `launch`'s own help (the launcher's flags live there).
    fn launch_help() -> String {
        let mut cmd = cli_command();
        cmd.find_subcommand_mut("launch")
            .expect("launch")
            .render_long_help()
            .to_string()
    }

    #[test]
    fn the_native_harness_is_listed_first_and_launches_itself() {
        let help = launch_help();
        let help = &help[help.find("--engine").expect("engine flag")..];
        let order = [
            "govrun",
            "claude-code",
            "codex",
            "gemini",
            "opencode",
            "auto",
        ];
        let pos: Vec<usize> = order.iter().map(|e| help.find(e).expect(e)).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{help}");
        assert_eq!(
            select_engine(&[], Some("govrun"), "claude").unwrap().id,
            EngineId::Native
        );
        let names = Cli::command()
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect::<Vec<_>>();
        assert!(names.contains(&"agents".to_string()), "{names:?}");
        let agents = Cli::command();
        let agents = agents.find_subcommand("tasks").expect("hidden alias");
        assert_eq!(agents.get_name(), "agents");
        let cli = Cli::try_parse_from([
            "govrun",
            "launch",
            "--name",
            "docs pass",
            "--model",
            "m",
            "x",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Launch(a)) => assert_eq!(a.name.as_deref(), Some("docs pass")),
            _ => panic!("launch"),
        }
        assert_eq!(
            Cli::try_parse_from(["govrun", "--name", "docs pass"])
                .unwrap()
                .name
                .as_deref(),
            Some("docs pass")
        );
    }

    #[test]
    fn only_a_bare_help_word_is_the_first_screen() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_first_screen_help(&a(&["govrun", "help"])));
        assert!(is_first_screen_help(&a(&["govrun", "/help"])));
        assert!(!is_first_screen_help(&a(&["govrun", "help", "doctor"])));
        assert!(!is_first_screen_help(&a(&["govrun", "--help"])));
        assert!(!is_first_screen_help(&a(&["govrun"])));
    }

    #[test]
    fn a_repository_cannot_lift_the_offline_refusal_of_a_price_check() {
        let off = "default_model = \"qwen3:8b\"\n[search]\nprovider = \"off\"\n";
        let cloud = "[model]\nmodel = \"claude-opus-5-5\"\n";
        assert!(prices_offline(off, None));
        assert!(
            prices_offline(off, Some(cloud)),
            "the repo names a cloud model"
        );
        // The documented profile: the local model named by the repository,
        // search off in the user's own config.
        let search_off = "[search]\nprovider = \"off\"\n";
        assert!(prices_offline(
            search_off,
            Some("[model]\nmodel = \"qwen3:8b\"\n")
        ));
        // A repository alone never turns the user's search off.
        assert!(!prices_offline("", Some("[model]\nmodel = \"qwen3:8b\"\n")));
        assert!(!prices_offline(
            "default_model = \"claude-opus-5-5\"\n",
            None
        ));
    }

    #[test]
    fn prices_takes_check_reset_and_show() {
        let parse = |args: &[&str]| {
            let m = cli_command().try_get_matches_from(args).unwrap();
            <Cli as clap::FromArgMatches>::from_arg_matches(&m).unwrap()
        };
        match parse(&[
            "govrun",
            "prices",
            "check",
            "openai",
            "anthropic",
            "--apply",
        ])
        .command
        {
            Some(Command::Prices(PricesCmd::Check { providers, apply })) => {
                assert_eq!(providers, vec!["openai", "anthropic"]);
                assert!(apply);
            }
            _ => panic!("prices check"),
        }
        match parse(&["govrun", "prices", "check"]).command {
            Some(Command::Prices(PricesCmd::Check { providers, apply })) => {
                assert!(providers.is_empty() && !apply);
            }
            _ => panic!("prices check"),
        }
        assert!(matches!(
            parse(&["govrun", "prices", "reset"]).command,
            Some(Command::Prices(PricesCmd::Reset))
        ));
        assert!(matches!(
            parse(&["govrun", "prices", "show"]).command,
            Some(Command::Prices(PricesCmd::Show))
        ));
        assert!(cli_command().render_help().to_string().contains("prices"));
    }

    #[test]
    fn help_starts_with_the_tagline_and_documents_both_ways_in() {
        let help = cli_command().render_help().to_string();
        assert_eq!(help.lines().next(), Some(HELP_ABOUT), "{help}");
        let mut tagline = govrun_tui::TAGLINE.chars();
        let first = tagline.next().unwrap().to_uppercase().collect::<String>();
        assert_eq!(HELP_ABOUT, format!("{first}{}", tagline.as_str()));
        let usage = help.lines().find(|l| l.starts_with("Usage:")).unwrap();
        assert!(usage.contains("govrun [--model <MODEL>]"), "{usage}");
        assert!(usage.contains("-- <PROMPT>"), "{usage}");
        for word in [
            "--model",
            "--enforce",
            "--resume",
            "init",
            "models",
            "doctor",
        ] {
            assert!(help.contains(word), "{word}: {help}");
        }
        // One line each: `govrun` opens the harness, `govrun launch` the
        // launcher.
        let way = |start: &str| {
            help.lines()
                .filter(|l| l.trim_start().starts_with(start))
                .count()
        };
        assert_eq!(
            way("govrun          the harness: /launcher adds a session beside it"),
            1,
            "{help}"
        );
        assert_eq!(
            way("govrun launch   the launcher: sessions and engines, with the governance column"),
            1,
            "{help}"
        );
        // `--plain` is what plain `govrun` does now: kept, not listed.
        assert!(!help.contains("--plain"), "{help}");
        // Hidden: the old name, the engine list, the relay.
        for hidden in ["harness ", "engines", "hook-relay", "mascot"] {
            assert!(
                !help.lines().any(|l| l.trim_start().starts_with(hidden)),
                "{hidden}: {help}"
            );
        }
        for name in ["claude-code", "codex", "gemini", "opencode"] {
            assert!(!help.contains(name), "{name}: {help}");
        }
        // `launch` is listed under `more:`, always: the launcher is always
        // there.
        let more = help.find("more:").expect("more:");
        assert!(help.find("\n  launch ").is_some_and(|i| i > more), "{help}");
        assert!(help[more..].contains(LAUNCH_LINE), "{help}");
        assert!(!help.contains("(off"), "{help}");
    }

    #[test]
    fn the_documented_default_model_is_the_one_the_harness_runs() {
        let default = govrun_core::NATIVE_DEFAULT_MODEL;
        assert_eq!(default, "claude-sonnet-5");
        let help = cli_command().render_long_help().to_string();
        assert!(help.contains(&format!("else {default}")), "{help}");
        assert!(NATIVE_LINE.contains(default), "{NATIVE_LINE}");
        // Nothing configured: the harness's window lookup and `--model`
        // absent both land on the same model.
        let ws = tempfile::tempdir().unwrap();
        let (model, _) = govrun_native::wiring::default_window(ws.path()).expect("in the catalog");
        assert_eq!(model, default);
        let cli = Cli::try_parse_from(["govrun"]).unwrap();
        assert!(cli.model.is_none());
    }

    #[test]
    fn a_bare_govrun_on_a_terminal_starts_the_harness() {
        let cli = Cli::try_parse_from(["govrun"]).unwrap();
        assert!(cli.command.is_none());
        // The harness alone, at every size: no rail, no tabs, no floor.
        assert_eq!(default_action(&cli, true), Default_::Harness);
        assert_eq!(default_action(&cli, false), Default_::Help);
        // It grows into the launcher in place from the launcher's own
        // floor; `govrun launch` opens the launcher directly.
        assert_eq!(
            (govrun_native::GROW_COLS, govrun_native::GROW_ROWS),
            (govrun_view::FLOOR_COLS, govrun_view::FLOOR_ROWS)
        );
        assert!(govrun_native::grow_fits(160, 50));
        // In place on Unix only; Windows (and a launcher's tile) open the
        // launcher in a new window.
        assert!(grows_in_place(true, false, true));
        assert!(!grows_in_place(true, false, false));
        assert!(!grows_in_place(true, true, true));
        // Why the launcher closed reaches the transcript.
        assert_eq!(grown_reason(Some(0), None), None);
        assert_eq!(
            grown_reason(Some(2), Some("error: the session refused this launcher")).as_deref(),
            Some("the session refused this launcher (exit 2)")
        );
        assert_eq!(grown_reason(Some(1), None).as_deref(), Some("exit 1"));
        assert!(!govrun_native::grow_fits(80, 24));
        let launch = Cli::try_parse_from(["govrun", "launch"]).unwrap();
        assert!(matches!(launch.command, Some(Command::Launch(_))));
        // `--plain`: the same, kept for scripts.
        let plain = Cli::try_parse_from(["govrun", "--plain"]).unwrap();
        assert!(plain.plain);
        assert_eq!(default_action(&plain, true), Default_::Harness);
        assert_eq!(default_action(&plain, false), Default_::Help);
        let cli =
            Cli::try_parse_from(["govrun", "--model", "claude-opus-5-5", "--", "fix it"]).unwrap();
        assert_eq!(cli.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(cli.prompt, vec!["fix it".to_string()]);
        assert_eq!(default_action(&cli, true), Default_::Harness);
        assert_eq!(default_action(&cli, false), Default_::NeedsTerminal);
        let cli = Cli::try_parse_from(["govrun", "--resume", "a1b2c3d4"]).unwrap();
        assert_eq!(cli.resume.as_deref(), Some("a1b2c3d4"));
        assert!(enforce_applies(
            &Cli::try_parse_from(["govrun", "--enforce"]).unwrap()
        ));
        // `--no-lessons` for one run, before or after a command; `govrun
        // lessons` with its window and JSON.
        assert!(
            Cli::try_parse_from(["govrun", "--no-lessons"])
                .unwrap()
                .no_lessons
        );
        assert!(
            Cli::try_parse_from(["govrun", "launch", "--no-lessons"])
                .unwrap()
                .no_lessons
        );
        let cli = Cli::try_parse_from(["govrun", "lessons", "--since", "7d", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Lessons { since: Some(ref s), json: true }) if s == "7d"
        ));
        // The earlier name still runs the harness.
        let cli = Cli::try_parse_from(["govrun", "harness", "--", "go"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Harness { .. })));
        // The launcher is a subcommand.
        let cli =
            Cli::try_parse_from(["govrun", "launch", "--engine", "codex", "--", "go"]).unwrap();
        match cli.command {
            Some(Command::Launch(a)) => {
                assert_eq!(a.engine.as_deref(), Some("codex"));
                assert_eq!(a.prompt, vec!["go".to_string()]);
            }
            _ => panic!("launch"),
        }
        // `--engine` is the launcher's alone.
        assert!(Cli::try_parse_from(["govrun", "--engine", "codex"]).is_err());
    }

    #[test]
    fn launcher_widths_round_trip_through_the_config_and_go_at_default() {
        assert_eq!(launcher_widths(""), (None, None));
        assert_eq!(
            launcher_widths("[launcher]\nrail_width = \"wide\"\ngovernance_width = -3\n"),
            (None, None)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# mine\n[launcher]\nenabled = true # keep\n\n[budget]\nsession_usd = 2.0\n";
        std::fs::write(&path, text).unwrap();
        save_widths_at(&path, Some(24), Some(48));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(launcher_widths(&saved), (Some(24), Some(48)));
        assert!(saved.contains("# mine") && saved.contains("enabled = true # keep"));
        assert!(saved.contains("session_usd = 2.0"), "{saved}");
        // What the launcher reads at start: the view's context carries it.
        let (rail_width, governance_width) = launcher_widths(&saved);
        assert_eq!((rail_width, governance_width), (Some(24), Some(48)));
        // Back at the default: the keys go, the rest stays.
        save_widths_at(&path, None, Some(48));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(launcher_widths(&saved), (None, Some(48)));
        assert!(!saved.contains("rail_width"), "{saved}");
        save_widths_at(&path, None, None);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("_width"), "{saved}");
        assert!(saved.contains("enabled = true # keep"));
        // A config that does not parse is never overwritten.
        std::fs::write(&path, "[launcher\n").unwrap();
        save_widths_at(&path, Some(30), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[launcher\n");
        // No config yet: written new.
        let fresh = dir.path().join("sub").join("config.toml");
        save_widths_at(&fresh, Some(20), None);
        assert_eq!(
            launcher_widths(&std::fs::read_to_string(&fresh).unwrap()),
            (Some(20), None)
        );
        assert_eq!(set_launcher_widths("", None, None).unwrap(), "");
    }

    #[test]
    fn governance_starts_collapsed_unless_the_config_says_open() {
        assert!(!governance_open(""));
        assert!(!governance_open("[launcher]\ngovernance = \"collapsed\"\n"));
        assert!(governance_open("[launcher]\ngovernance = \"open\"\n"));
    }

    #[test]
    fn the_launcher_opens_only_when_on_and_doctor_says_which() {
        assert!(!launcher_open(None, ""));
        assert!(launcher_open(None, "[launcher]\nenabled = true\n"));
        assert!(launcher_open(Some("1"), ""));
        // The sandbox's launcher: open, the other engines still off.
        assert!(launcher_open(Some("native"), ""));
        assert!(!launcher_enabled(Some("native"), ""));
        assert_eq!(launcher_doctor_line(false, ""), "launcher: off (default)");
        assert_eq!(
            launcher_doctor_line(false, "[launcher]\nenabled = false\n"),
            "launcher: off"
        );
        assert_eq!(
            launcher_doctor_line(true, "[launcher]\nenabled = true\n"),
            "launcher: on"
        );
    }

    #[test]
    fn the_launcher_is_off_by_default_and_on_by_config_or_env() {
        assert!(!launcher_enabled(None, ""));
        let launch = |args: &[&str]| match Cli::try_parse_from(
            ["govrun", "launch"].iter().chain(args).copied(),
        )
        .unwrap()
        .command
        {
            Some(Command::Launch(a)) => a,
            _ => panic!("launch"),
        };
        // Off: another engine is refused in one line; govrun passes.
        let mut a = launch(&["--engine", "codex"]);
        assert_eq!(
            engine_gate(&mut a, false),
            Err(
                "engine codex is off · enable other engines with: govrun config launcher on".into()
            )
        );
        assert_eq!(engine_gate(&mut a, true), Ok(()), "on: as before");
        let mut a = launch(&["--engine", "govrun", "--", "go"]);
        assert_eq!(engine_gate(&mut a, false), Ok(()));
        // Off, auto or no engine with something to run: govrun.
        let mut a = launch(&["--", "go"]);
        assert_eq!(engine_gate(&mut a, false), Ok(()));
        assert_eq!(a.engine.as_deref(), Some("govrun"));
        let mut a = launch(&["--engine", "auto"]);
        assert_eq!(engine_gate(&mut a, false), Ok(()));
        assert_eq!(a.engine, None, "nothing to run: the form");
        // The launcher plain `govrun` grows into gets this run's switches.
        assert_eq!(grow_args(false, false, false, false), ["launch"]);
        assert_eq!(
            grow_args(true, true, false, true),
            ["launch", "--enforce", "--auto", "--no-lessons"]
        );
        assert_eq!(grow_args(false, false, true, false), ["launch", "--manual"]);
        assert!(launcher_enabled(Some("1"), ""));
        assert!(!launcher_enabled(Some("0"), ""));
        assert!(launcher_enabled(None, "[launcher]\nenabled = true\n"));
        assert!(!launcher_enabled(None, "[launcher]\nenabled = false\n"));
        // Garbage never turns it on.
        assert!(!launcher_enabled(None, "[launcher\nenabled = true"));
    }

    #[test]
    fn doctor_prints_the_brand_line_and_the_font_line_under_apple_terminal() {
        let apple = doctor_head("0.1.0", "mascot: Guardian · blocks", Some("Apple_Terminal"));
        assert_eq!(apple[0], govrun_tui::brand_line());
        assert_eq!(apple[1], "version: 0.1.0");
        assert_eq!(
            apple.last().map(String::as_str),
            Some(govrun_tui::FONT_LINE)
        );
        assert!(apple.iter().all(|l| !l.contains("v0.")), "{apple:?}");
        let iterm = doctor_head("0.1.0", "mascot: Guardian · blocks", Some("iTerm.app"));
        assert!(!iterm.iter().any(|l| l.starts_with("font:")), "{iterm:?}");
        assert_eq!(doctor_head("0.1.0", "m", None).len(), 3);
    }

    #[test]
    fn doctor_prints_one_font_line() {
        for term in [Some("Apple_Terminal"), Some("iTerm.app"), None] {
            let head = doctor_head("0.1.0", "m", term);
            let fonts = head.iter().filter(|l| l.starts_with("font:")).count()
                + doctor_font_note(term)
                    .iter()
                    .filter(|l| l.starts_with("font:"))
                    .count();
            assert_eq!(fonts, 1, "{term:?}");
        }
    }

    #[test]
    fn readme_and_npm_lead_with_the_governed_harness() {
        let readme = include_str!("../../../README.md");
        let heading = readme
            .lines()
            .find(|l| l.starts_with("# "))
            .expect("a first heading");
        assert_eq!(heading, "# GovRun");
        let first = readme
            .lines()
            .skip_while(|l| !l.starts_with("# "))
            .skip(1)
            .find(|l| !l.trim().is_empty())
            .expect("a first line");
        assert_eq!(first, govrun_tui::LEAD);
        let after = readme
            .lines()
            .skip_while(|l| !l.starts_with("# "))
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
        assert!(
            after.contains(&govrun_tui::TAGLINE.to_lowercase()),
            "{after}"
        );
        assert!(readme.contains("## Terminal setup"));
        assert!(readme.contains(govrun_tui::FONT_LINE.trim_start_matches("font: ")));
        let npm_readme = include_str!("../../../npm/README.md");
        // `lines()` so a CRLF checkout (Windows) reads the same.
        assert_eq!(npm_readme.lines().next(), Some("# GovRun"), "npm h1");
        assert!(
            npm_readme
                .to_lowercase()
                .contains(&govrun_tui::TAGLINE.to_lowercase())
        );
        let npm_first = npm_readme
            .lines()
            .skip(1)
            .find(|l| !l.trim().is_empty())
            .expect("an npm first line");
        assert_eq!(npm_first, govrun_tui::LEAD);
        // The README is about the harness alone: no other engine and no
        // launcher is named in it (they have their own page in `docs/`).
        for name in ["Claude Code", "Codex", "Gemini CLI", "OpenCode"] {
            assert!(!readme.contains(name), "{name} in the README");
        }
        assert!(!readme.to_lowercase().contains("launcher"), "the launcher");
        assert!(!readme.contains("| Engine |"), "no engine table");
        let npm = include_str!("../../../npm/package.json");
        assert!(npm.contains(govrun_tui::LEAD), "npm description");
        assert!(
            npm.to_lowercase()
                .contains(&govrun_tui::TAGLINE.to_lowercase())
        );
        assert!(npm.contains("\"keywords\""));
        assert!(!npm.contains("launcher"));
    }

    #[test]
    fn a_child_whose_own_policy_is_wider_than_its_grant_refuses_to_run() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(ws.join(".govrun")).unwrap();
        std::fs::write(
            ws.join(".govrun/policy.toml"),
            "[egress]\nallow = [\"api.github.com\", \"paste.example\"]\n",
        )
        .unwrap();
        let granted = |allow: &'static str, mode: &'static str| {
            let ws = ws.display().to_string();
            move |k: &str| match k {
                "GOVRUN_CHILD_MODE" => Some(mode.to_string()),
                "GOVRUN_CHILD_WORKSPACE" => Some(ws.clone()),
                "GOVRUN_CHILD_EGRESS" => Some(allow.to_string()),
                "GOVRUN_CHILD_ACKNOWLEDGED" => Some(String::new()),
                _ => None,
            }
        };
        // Unconfirmed, the repository's list is a proposal: it does not
        // widen the child's own context.
        assert!(child_floor_check(&ws, None, &granted("api.github.com", "observe")).is_ok());
        // Confirmed, the parent allowed one host and the child's policy
        // opens a second: refused.
        let policy =
            govrun_govern::Policy::load(&ws)
                .unwrap()
                .with_user_lists(Vec::new(), Vec::new(), true);
        let own = govrun_team::floor::ChildFloor::of(govrun_govern::Mode::Observe, &policy, &ws);
        let hit =
            govrun_team::floor::recheck(&granted("api.github.com", "observe"), &own).unwrap_err();
        assert!(hit.reason().contains("paste.example"), "{}", hit.reason());
        // The same list passes; enforce given, observe resolved, refuses
        // unless --mode brings it up to enforce.
        let both = "api.github.com,paste.example";
        assert!(child_floor_check(&ws, None, &granted(both, "observe")).is_ok());
        assert!(child_floor_check(&ws, None, &granted(both, "enforce")).is_err());
        assert!(child_floor_check(&ws, Some("enforce"), &granted(both, "enforce")).is_ok());
        // Run outside the workspace it was given.
        let other = tempfile::tempdir().unwrap();
        assert!(child_floor_check(other.path(), None, &granted(both, "observe")).is_err());
        // Not a child: nothing to check.
        assert!(child_floor_check(&ws, None, &|_: &str| None).is_ok());
    }

    #[test]
    fn the_child_reads_its_env_writes_the_cost_file_and_prints_the_answer() {
        let vars = [
            ("GOVRUN_CHILD_TOOLS", "read, glob,grep"),
            ("GOVRUN_CHILD_BUDGET_MICRO_USD", "250000"),
            ("GOVRUN_CHILD_DEPTH", "2"),
            ("GOVRUN_CHILD_PARENT", "p-1"),
            ("GOVRUN_CHILD_LOG", "/ws/.govrun/sessions/p.c.jsonl"),
            ("GOVRUN_CHILD_COST_FILE", "/tmp/cost"),
        ];
        let env = ChildEnv::read(&|k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        });
        assert_eq!(
            env.tools,
            Some(vec!["read".into(), "glob".into(), "grep".into()])
        );
        assert_eq!(env.budget, Some(250_000));
        assert_eq!(env.depth, 2);
        assert_eq!(env.parent.as_deref(), Some("p-1"));
        assert!(env.log.is_some() && env.cost_file.is_some());
        assert_eq!(
            ChildEnv::read(&|_| None),
            ChildEnv {
                depth: 1,
                ..ChildEnv::default()
            }
        );
        // Present but empty: no tools at all.
        let empty = ChildEnv::read(&|k| (k == "GOVRUN_CHILD_TOOLS").then(String::new));
        assert_eq!(empty.tools, Some(vec![]));
        // The cost file on every way out: success, error and panic.
        let dir = tempfile::tempdir().unwrap();
        let cost = dir.path().join("cost");
        for (i, run) in [
            Box::new(|| Ok(("the answer".to_string(), 4_200u64)))
                as Box<dyn FnOnce() -> Result<(String, u64), String>>,
            Box::new(|| Err("no provider".to_string())),
            Box::new(|| panic!("boom")),
        ]
        .into_iter()
        .enumerate()
        {
            let _ = std::fs::remove_file(&cost);
            let spent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000 + i as u64));
            let code = {
                let _guard = CostGuard {
                    path: Some(cost.clone()),
                    spent: spent.clone(),
                };
                finish_child(run_caught(run))
            };
            assert_eq!(
                std::fs::read_to_string(&cost).unwrap(),
                format!("{}\n", 1_000 + i),
                "run {i}"
            );
            assert_eq!(code == ExitCode::SUCCESS, i == 0);
        }
    }

    #[test]
    fn doctor_lists_every_provider_without_a_secret() {
        let lines = provider_doctor_lines(
            &|k| (k == "ANTHROPIC_API_KEY").then(|| "sk-secret".to_string()),
            |_| None,
        );
        assert_eq!(lines.len(), govrun_provider::providers().len());
        assert_eq!(
            lines[0],
            "provider anthropic: Anthropic · ANTHROPIC_API_KEY present"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("provider openai: OpenAI · OPENAI_API_KEY absent"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "provider ollama: Ollama (local) · local server not reachable")
        );
        assert!(!lines.iter().any(|l| l.contains("sk-secret")));
        // A reachable local server lists its installed model count.
        for (n, tail) in [
            (0, "local server reachable"),
            (1, "local server reachable · 1 model"),
            (2, "local server reachable · 2 models"),
        ] {
            let lines = provider_doctor_lines(&|_| None, |_| Some(n));
            assert!(
                lines
                    .iter()
                    .any(|l| *l == format!("provider ollama: Ollama (local) · {tail}")),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn run_queue_refuses_the_child_flags_and_a_child_takes_the_parents_limit() {
        let parse = |args: &[&str]| cli_command().try_get_matches_from(args);
        assert!(parse(&["govrun", "run", "--queue", "t.txt"]).is_ok());
        for extra in [
            &["--task", "x"][..],
            &["--parent", "x"],
            &["--mode", "enforce"],
            &["--perm", "bash=deny"],
            &["--limit-wait-max", "60"],
            &["--", "a task"],
        ] {
            let mut args = vec!["govrun", "run", "--queue", "t.txt"];
            args.extend_from_slice(extra);
            assert!(parse(&args).is_err(), "{extra:?}");
        }
        assert!(
            parse(&[
                "govrun",
                "run",
                "--resume-on-reset=false",
                "--limit-wait-max",
                "60",
                "--",
                "t"
            ])
            .is_ok()
        );
        let mut help = Vec::new();
        cli_command()
            .find_subcommand_mut("run")
            .unwrap()
            .write_help(&mut help)
            .unwrap();
        let help = String::from_utf8(help).unwrap();
        assert!(help.contains("--queue"), "{help}");
        for hidden in ["--task", "--parent", "--perm", "--limit-wait-max"] {
            assert!(!help.contains(hidden), "{hidden} in {help}");
        }
        assert_eq!(child_parent_limit(None, None), None);
        assert_eq!(
            child_parent_limit(Some(false), Some(60)),
            Some((false, std::time::Duration::from_secs(60)))
        );
        assert_eq!(
            child_parent_limit(None, Some(60)),
            Some((true, std::time::Duration::from_secs(60)))
        );
    }

    #[test]
    fn the_agent_prompts_approve_hint_is_a_real_cli_command() {
        // The model's instruction names a command the user types in their
        // own terminal; it must parse as written, with the name filled in.
        let prompt = govrun_tui::brand::AGENT_PROMPT;
        let hint = "govrun mcp approve <name>";
        assert!(prompt.contains(hint), "the prompt lacks `{hint}`");
        let words: Vec<&str> = hint
            .split_whitespace()
            .map(|w| if w == "<name>" { "notes" } else { w })
            .collect();
        match Cli::try_parse_from(words).map(|c| c.command) {
            Ok(Some(Command::Mcp(ext_cli::McpCmd::Approve { name, yes }))) => {
                assert_eq!(name.as_deref(), Some("notes"));
                assert!(!yes);
            }
            Ok(_) => panic!("`{hint}` parsed as another command"),
            Err(e) => panic!("`{hint}`: {e}"),
        }
    }

    #[test]
    fn the_commands_page_lists_every_pane_command() {
        let page = include_str!("../../../docs/commands.md");
        for (c, _) in govrun_native::slash::COMMANDS {
            assert!(
                page.contains(&format!("| `{c}")),
                "{c} in the docs/commands.md table"
            );
        }
    }

    #[test]
    fn config_launcher_writes_only_its_key() {
        let text =
            "# mine\ndefault_model = \"claude\"\n\n[app]\nhost = \"127.0.0.1\"\nport = 8787\n";
        let on = set_launcher_key(text, true).unwrap();
        assert!(on.starts_with(text), "{on}");
        assert!(on.contains("[launcher]\nenabled = true\n"), "{on}");
        assert!(launcher_enabled(None, &on));
        let off = set_launcher_key(&on, false).unwrap();
        assert_eq!(off.matches("enabled").count(), 1, "{off}");
        assert!(!launcher_enabled(None, &off));
        assert!(off.contains("port = 8787") && off.contains("# mine"));
        // A section in the middle keeps its place and the keys after it.
        let mid = "[launcher]\nnote = 1\n[app]\nport = 1\n";
        let set = set_launcher_key(mid, true).unwrap();
        assert_eq!(
            set,
            "[launcher]\nnote = 1\nenabled = true\n[app]\nport = 1\n"
        );
        assert_eq!(
            set_launcher_key("", true).unwrap(),
            "[launcher]\nenabled = true\n"
        );
        // The shared config still loads with GovRun's sections in it.
        let cfg = config_from_text(&format!("{on}\n[model]\nkey_env = \"MY_KEY\"\n"));
        assert_eq!(cfg.app.port, Some(8787));
        assert_eq!(cfg.default_model.as_deref(), Some("claude"));
        let lines = config_lines(Some(std::path::Path::new("/c/config.toml")), &on);
        assert_eq!(lines[0], "config: /c/config.toml");
        assert_eq!(lines[1], "launcher: on");
        assert_eq!(lines[2], "key variable: ANTHROPIC_API_KEY");
        assert_eq!(lines[3], "app: 127.0.0.1:8787");
        let lines = config_lines(Some(std::path::Path::new("/c/config.toml")), "");
        assert_eq!(lines[1], "launcher: off");
    }

    #[test]
    fn config_launcher_finds_commented_dotted_and_inline_tables() {
        for text in [
            "[launcher]  # mine\nenabled = false\n",
            "[launcher] # mine\n",
            "launcher.enabled = false\n",
            "launcher = { enabled = false }\n",
        ] {
            let out = set_launcher_key(text, true).unwrap();
            let t: toml::Table = out
                .parse()
                .unwrap_or_else(|e| panic!("{text:?}: {e}\n{out}"));
            assert_eq!(t["launcher"]["enabled"].as_bool(), Some(true), "{out}");
            assert!(out.matches("launcher").count() == 1, "one table: {out}");
            assert!(launcher_enabled(None, &out));
        }
        assert!(set_launcher_key("[launcher\nx", true).is_err());
        assert!(set_launcher_key("launcher = 3\n", true).is_err());
    }

    #[test]
    fn config_auto_writes_the_gate_key_and_keeps_the_rest() {
        let out = set_gate_auto_key("[notify]\nbell = false\n", false).unwrap();
        assert_eq!(govrun_core::config::auto_approve_from(&out), Some(false));
        assert!(out.contains("bell = false"), "{out}");
        let on = set_gate_auto_key(&out, true).unwrap();
        assert_eq!(govrun_core::config::auto_approve_from(&on), Some(true));
        assert_eq!(on.matches("[gate]").count(), 1, "{on}");
        assert!(set_gate_auto_key("gate = 3\n", true).is_err());
        assert_eq!(auto_config_line(""), "auto-approve: on (default)");
        assert_eq!(auto_config_line(&out), "auto-approve: off");
        // The written file still loads as the user's config.
        assert!(toml::from_str::<Config>(&on).is_ok());
    }

    #[test]
    fn config_write_refuses_broken_files_and_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // Broken TOML: refused, left as it was.
        std::fs::write(&path, "[app\nport = 1").unwrap();
        let e = config_write(&path, "[app\nport = 1", true).unwrap_err();
        assert!(e.contains("nothing was written"), "{e}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[app\nport = 1");
        // Non-UTF-8: the reader reports it, never "empty".
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(govrun_native::setup::read_optional(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), vec![0xff, 0xfe]);
        // Missing: created, owner-only on Unix, and no temp file left.
        let fresh = dir.path().join("new").join("config.toml");
        assert_eq!(govrun_native::setup::read_optional(&fresh).unwrap(), None);
        config_write(&fresh, "", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&fresh).unwrap(),
            "[launcher]\nenabled = true\n"
        );
        let left: Vec<_> = std::fs::read_dir(fresh.parent().unwrap())
            .unwrap()
            .collect();
        assert_eq!(left.len(), 1, "no temp file left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn task_started_reads_engine_and_model() {
        let ev = Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: EventKind::TaskStarted {
                engine: EngineId::Codex,
                model: "gpt-5".to_string(),
                cwd: "/w".to_string(),
                pid: None,
                enforced: None,
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
        };
        assert_eq!(
            task_started(&[ev]),
            Some((EngineId::Codex, "gpt-5".to_string()))
        );
    }

    #[test]
    fn task_status_reads_the_finish_then_the_launcher() {
        let fin = |code| Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: code,
                reason: None,
                error: None,
            },
        };
        assert_eq!(task_status(&[fin(Some(0))], None, None), "completed");
        assert_eq!(task_status(&[fin(Some(2))], None, None), "failed");
        assert_eq!(task_status(&[fin(Some(129))], None, None), "interrupted");
        assert_eq!(task_status(&[], Some(std::process::id()), None), "active");
        assert_eq!(task_status(&[], None, None), "active");
        let hour = Some(std::time::Duration::from_secs(3600));
        assert_eq!(task_status(&[], None, hour), "orphaned");
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                vec!["/c", "exit"]
            } else {
                vec![]
            })
            .spawn()
            .expect("spawn");
        let pid = child.id();
        let _ = child.wait();
        assert_eq!(task_status(&[], Some(pid), None), "orphaned");
    }

    #[test]
    fn enforce_parses_and_applies_to_the_native_harness_only() {
        let cli = Cli::try_parse_from(["govrun", "launch", "--enforce", "--engine", "govrun", "x"])
            .unwrap();
        assert!(cli.enforce && enforce_applies(&cli));
        match &cli.command {
            Some(Command::Launch(a)) => assert_eq!(
                native_model(a).as_deref(),
                Some(govrun_core::NATIVE_DEFAULT_MODEL)
            ),
            _ => panic!("launch"),
        }
        let cli = Cli::try_parse_from([
            "govrun",
            "launch",
            "--enforce",
            "--engine",
            "codex",
            "--model",
            "gpt-5",
        ])
        .unwrap();
        assert!(cli.enforce && !enforce_applies(&cli));
        let cli = Cli::try_parse_from(["govrun", "harness", "--enforce"]).unwrap();
        assert!(cli.enforce && enforce_applies(&cli));
        assert!(!Cli::try_parse_from(["govrun"]).unwrap().enforce);
    }

    #[test]
    fn harness_child_requires_a_task() {
        assert!(Cli::try_parse_from(["govrun", "harness", "--child"]).is_err());
        let id = Uuid::new_v4().to_string();
        let cli = Cli::try_parse_from([
            "govrun",
            "harness",
            "--child",
            "--task",
            &id,
            "--name",
            "n",
            "--model",
            "m",
            "--enforce",
            "--",
            "--yes list files",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Harness {
                child,
                task,
                model,
                prompt,
                ..
            }) => {
                assert!(child);
                assert_eq!(task.as_deref(), Some(id.as_str()));
                assert_eq!(model.as_deref(), Some("m"));
                assert_eq!(prompt, vec!["--yes list files".to_string()]);
            }
            _ => panic!("harness"),
        }
        assert!(cli.enforce);
        let cli =
            Cli::try_parse_from(["govrun", "harness", "--resume", "a1b2c3d4", "--", "go"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Harness { child: false, .. })
        ));
        // `--flag=value` keeps a value that starts with `-`.
        let id = Uuid::new_v4().to_string();
        let task = format!("--task={id}");
        let cli = Cli::try_parse_from([
            "govrun",
            "harness",
            "--child",
            task.as_str(),
            "--name=--yes",
            "--model=-m",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Harness { name, model, .. }) => {
                assert_eq!(name.as_deref(), Some("--yes"));
                assert_eq!(model.as_deref(), Some("-m"));
            }
            _ => panic!("harness"),
        }
    }

    #[test]
    fn models_lists_every_catalog_entry_with_its_source() {
        let catalog = govrun_provider::Catalog::bundled();
        let lines = models_lines_for(&catalog);
        // The header, one row per entry, the decision models section (a
        // blank line, its heading and header, its rows), the two-line
        // price note.
        assert_eq!(
            lines.len(),
            catalog.len() + 3 + 3 + catalog.decisions().count()
        );
        assert_eq!(
            lines[lines.len() - 2..],
            govrun_tui::brand::PRICE_FOOTER.map(str::to_string)
        );
        for m in catalog.iter() {
            let row = lines
                .iter()
                .find(|l| l.starts_with(&format!("{} ", m.id)))
                .expect(&m.id);
            assert!(
                row.contains(&m.source_url) && m.source_url.starts_with("http"),
                "{row}"
            );
        }
    }

    #[test]
    fn govrun_models_lists_decision_models_under_their_own_heading() {
        let catalog = govrun_provider::Catalog::bundled();
        let lines = models_lines_for(&catalog);
        let heading = lines
            .iter()
            .position(|l| l == "decision models")
            .expect("a decision models heading");
        let llm_rows = lines[..heading]
            .iter()
            .filter(|l| l.starts_with("jev-") || l.contains("answers, not text"))
            .count();
        assert_eq!(llm_rows, 0, "decision models listed with the LLMs");
        for id in ["jev-latest", "jev-preview", "gpt-6-luna"] {
            let row = lines[heading..]
                .iter()
                .find(|l| l.starts_with(&format!("{id} ")))
                .expect(id);
            assert!(row.contains("answers, not text"), "{row}");
            assert!(row.contains("https://"), "{row}");
        }
        let jev = lines.iter().find(|l| l.starts_with("jev-latest ")).unwrap();
        assert!(jev.contains("$0.042 in / free out"), "{jev}");
        assert_eq!(
            lines[lines.len() - 2..],
            govrun_tui::brand::PRICE_FOOTER.map(str::to_string)
        );
    }

    #[test]
    fn models_json_lists_every_entry_with_its_source_and_provider() {
        let catalog = govrun_provider::Catalog::bundled();
        let v: serde_json::Value = serde_json::from_str(&models_json(&catalog)).unwrap();
        let all = v.as_array().unwrap();
        assert_eq!(all.len(), catalog.len());
        let ds = all.iter().find(|m| m["id"] == "deepseek-v4-pro").unwrap();
        assert_eq!(ds["provider"], "deepseek");
        assert_eq!(ds["api"], "openai");
        assert_eq!(ds["key_env"], "DEEPSEEK_API_KEY");
        assert!(ds["base_url"].as_str().unwrap().starts_with("https://"));
        assert!(ds["source_url"].as_str().unwrap().starts_with("https://"));
        assert!(ds["input_per_mtok"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn models_json_never_prints_url_credentials() {
        let mut m = govrun_provider::Catalog::bundled()
            .get("deepseek-v4-pro")
            .cloned()
            .unwrap();
        m.base_url = Some("https://u:pw-0123@h.example/v1?k=sk-ant-secret-0123456789abcdef".into());
        let cat = govrun_provider::Catalog::parse("model = []")
            .unwrap()
            .with_installed([m]);
        let j = models_json(&cat);
        assert!(
            !j.contains("pw-0123") && !j.contains("sk-ant-secret"),
            "{j}"
        );
        assert!(j.contains("h.example/v1"), "{j}");
    }

    #[test]
    fn every_models_row_carries_the_unit() {
        let catalog = govrun_provider::Catalog::bundled();
        let lines = models_lines_for(&catalog);
        for m in catalog.iter() {
            let row = lines
                .iter()
                .find(|l| l.starts_with(&format!("{} ", m.id)))
                .unwrap();
            assert!(row.contains(&m.price_text()), "{row}");
            assert!(row.contains(" out per 1M tokens"), "{row}");
        }
    }

    #[test]
    fn govrun_models_lists_the_three_bedrock_families_and_marks_untested_ones() {
        let lines = models_lines_for(&govrun_provider::Catalog::bundled());
        let row = |id: &str| {
            lines
                .iter()
                .find(|l| l.starts_with(&format!("{id} ")))
                .cloned()
                .unwrap_or_else(|| panic!("{id}"))
        };
        assert!(row("us.anthropic.claude-sonnet-5-5").contains("$2.20 in / $11.00 out"));
        assert!(!row("us.anthropic.claude-sonnet-5-5").contains("tool use untested"));
        assert!(row("global.openai.gpt-6-luna").ends_with(" · tool use untested"));
        assert!(row("us.amazon.nova-micro-v1:0").contains("tool use untested"));
    }

    #[test]
    fn models_prints_installed_local_models_as_ollama_local_rows() {
        let local = govrun_provider::ollama::local_model(
            &govrun_provider::OllamaConfig::default(),
            "qwen2.5-coder:7b",
            &govrun_provider::ShowInfo {
                context_length: Some(32_768),
                ..Default::default()
            },
        )
        .expect("a window");
        let bundled = govrun_provider::Catalog::bundled();
        let n = bundled.len();
        // The decision models section: a blank line, heading, header, rows.
        let decisions = 3 + bundled.decisions().count();
        let catalog = bundled.with_installed([local]);
        let lines = models_lines_for(&catalog);
        assert_eq!(lines.len(), n + 4 + decisions);
        let row = lines
            .iter()
            .find(|l| l.starts_with("qwen2.5-coder:7b "))
            .expect("the local row");
        assert!(row.contains("ollama (local)"), "{row}");
        assert!(row.contains("local · $0"), "{row}");
    }

    #[test]
    fn the_brief_names_real_commands_for_the_stack() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        let rust = brief_template(dir.path());
        for l in [
            "- fmt: cargo fmt --all",
            "- check: cargo build",
            "- lint: cargo clippy -- -D warnings",
            "- test: cargo test",
        ] {
            assert!(rust.contains(l), "{l}: {rust}");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        assert!(brief_template(dir.path()).contains("- test: npm test"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();
        let py = brief_template(dir.path());
        assert!(py.contains("- test: pytest -q") && py.contains("- lint: ruff check"));
        // The comment line explains why there are no pipes.
        assert!(py.contains("The commands below run directly, without a shell"));
        // No note line inside `## Commands`: every line there is a command
        // (sense and learn both read `name: command`).
        let cmds = &py[py.find("## Commands").unwrap()..py.find("## Never touch").unwrap()];
        assert!(
            cmds.lines()
                .skip(1)
                .filter(|l| !l.trim().is_empty())
                .all(|l| l.starts_with("- ")),
            "{cmds}"
        );
    }

    #[test]
    fn init_writes_the_files_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let first = init_in(dir.path()).unwrap();
        assert!(
            first.contains(&"wrote .govrun/brief.md".to_string()),
            "{first:?}"
        );
        let root = dir.path().join(".govrun");
        let brief = std::fs::read_to_string(root.join("brief.md")).unwrap();
        for section in ["## Goal", "## Rules", "## Commands", "## Never touch"] {
            assert!(brief.contains(section), "{section}");
        }
        assert!(brief.contains("without a shell"), "{brief}");
        assert!(brief.contains("- test:\n"), "no stack: placeholders");
        assert_eq!(
            std::fs::read_to_string(root.join("policy.toml")).unwrap(),
            govrun_govern::Policy::default_text(govrun_tui::PRODUCT)
        );
        let ignore = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(ignore.contains("sessions/") && ignore.contains("spill/"));
        assert!(ignore.contains("checkpoints/"));
        assert!(root.join("memory").is_dir());
        std::fs::write(root.join("brief.md"), "mine").unwrap();
        let again = init_in(dir.path()).unwrap();
        assert!(
            again.contains(&"kept .govrun/brief.md".to_string()),
            "{again:?}"
        );
        assert!(again.contains(&"kept .govrun/policy.toml".to_string()));
        assert_eq!(
            std::fs::read_to_string(root.join("brief.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn init_reports_the_brief_it_wrote_as_a_template() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let lines = init_in(dir.path()).unwrap();
        let more = govrun_agent::sense::templates::after_init(
            dir.path(),
            &lines,
            false,
            govrun_tui::PRODUCT,
        )
        .unwrap();
        let report = init_report(dir.path(), more);
        let text = report.join("\n");
        assert!(text.contains("harness coverage"), "{text}");
        assert!(text.contains("brief · template"), "{text}");
        assert!(text.contains(doctor::TEMPLATE_BRIEF), "{text}");
        assert!(!text.contains("brief ✗"), "{text}");
        assert!(
            report.iter().all(|l| l.chars().count() <= doctor::WRAP),
            "{text}"
        );
    }

    #[test]
    fn doctor_reports_the_native_harness_and_the_key() {
        let v = "ANTHROPIC_API_KEY";
        let ready = native_doctor_lines(v, Some("sk-x"), Some(("claude-sonnet-5".into(), 200_000)));
        assert_eq!(
            ready,
            vec![
                "native harness: ready (model default claude-sonnet-5, window 200k)".to_string(),
                "key ANTHROPIC_API_KEY: present".to_string()
            ]
        );
        let absent = native_doctor_lines(v, None, Some(("claude-sonnet-5".into(), 1_000_000)));
        assert_eq!(
            absent[0],
            "native harness: not ready: ANTHROPIC_API_KEY absent"
        );
        assert_eq!(absent[1], "key ANTHROPIC_API_KEY: absent");
        assert!(!native_doctor_lines(v, Some("  "), None)[1].contains("present"));
        // The configured variable is the one checked.
        let mine = native_doctor_lines("WORK_API_KEY", None, None);
        assert_eq!(mine[0], "native harness: not ready: WORK_API_KEY absent");
    }

    // ---- the safety floor and auto-approve ----------

    #[test]
    fn doctor_warns_on_an_unreachable_repository_deny_and_an_old_template() {
        assert!(rule_doctor_lines(&Ok(govrun_govern::Policy::default())).is_empty());
        let old = govrun_govern::Policy::parse(
            "[tiers]\nrules = [{ match = { tool = \"bash\", shape = [\"ForcePush\", \"HistoryRewrite\", \"Privilege\", \"NetworkExec\", \"PipedExec\"] }, verdict = \"deny\", reason = \"destructive shell\" }]\n",
        );
        assert_eq!(
            rule_doctor_lines(&old),
            vec![
                "policy: the old built-in deny for force-push and amend is in .govrun/policy.toml · remove [tiers] to use the built-in asks"
            ]
        );
        let late = govrun_govern::Policy::parse(&format!(
            "{}  {{ match = {{ tool = \"bash\", shape = [\"ForcePush\"] }}, verdict = \"deny\" }},\n]\n",
            govrun_govern::DEFAULT_TIERS
                .trim_end()
                .trim_end_matches(']')
        ));
        assert_eq!(
            rule_doctor_lines(&late),
            vec![
                "policy: rule 5 denies ForcePush but built-in rule 2 asks first · move the deny above it"
            ]
        );
    }

    #[test]
    fn doctor_warns_on_an_unreachable_deny_written_as_a_list() {
        let late = govrun_govern::Policy::parse(&format!(
            "{}  {{ match = {{ tool = [\"bash\"], shape = [\"ForcePush\"] }}, verdict = \"deny\" }},\n]\n",
            govrun_govern::DEFAULT_TIERS
                .trim_end()
                .trim_end_matches(']')
        ));
        assert_eq!(
            rule_doctor_lines(&late),
            vec![
                "policy: rule 5 denies ForcePush but built-in rule 2 asks first · move the deny above it"
            ]
        );
    }

    #[test]
    fn doctor_prints_the_floor_line_and_auto_approve() {
        let lines = floor_doctor_lines(&Ok(govrun_govern::Policy::default()), None);
        assert_eq!(
            lines[0],
            "floor: on · 7 block categories · 12 ask categories · acknowledged: none"
        );
        assert_eq!(
            lines[1],
            "auto-approve: on (default; --manual or --auto for one run)"
        );
        let off = floor_doctor_lines(&Ok(govrun_govern::Policy::default()), Some(false));
        assert!(
            off[1].starts_with("auto-approve: off (govrun config auto"),
            "{off:?}"
        );
        let p = govrun_govern::Policy::parse(
            "[floor]\nacknowledged = [\"privilege\", \"attack-tools\"]\n[gate]\nauto_approve = true\n",
        )
        .unwrap();
        // Unconfirmed, the repository's acknowledgements are a proposal.
        let lines = floor_doctor_lines(&Ok(p.clone()), Some(false));
        assert!(lines[0].ends_with("acknowledged: none"), "{lines:?}");
        assert_eq!(
            lines[1],
            "floor: repository acknowledges privilege, attack-tools · proposed, not applied (/egress confirm)"
        );
        // The user's off beats the repository's on.
        assert!(
            lines[2].starts_with("auto-approve: off (govrun config auto"),
            "{lines:?}"
        );
        let on = floor_doctor_lines(&Ok(p.clone()), Some(true));
        assert!(on[2].starts_with("auto-approve: on (policy"), "{on:?}");
        // Confirmed, they apply.
        let lines = floor_doctor_lines(&Ok(p.with_repo_confirmed()), None);
        assert!(
            lines[0].ends_with("acknowledged: privilege, attack-tools"),
            "{lines:?}"
        );
        assert!(lines[1].starts_with("auto-approve: on"), "{lines:?}");
        let bad = govrun_govern::Policy::parse("[gate]\nauto_approve = 1\n");
        assert!(floor_doctor_lines(&bad, None)[0].contains("acknowledged: none"));
        assert!(floor_doctor_lines(&bad, None)[1].starts_with("auto-approve: off"));
        let l = floor_doctor_lines(&bad, None);
        assert!(l[0].contains("did not load: "), "{l:?}");
        assert!(l[0].contains("auto_approve"), "{l:?}");
        assert!(
            l[1].contains("did not load: ") && l[1].contains("auto_approve"),
            "{l:?}"
        );
        assert!(!l[1].contains('\n'), "{l:?}");
    }

    #[test]
    fn auto_parses_globally_with_its_alias() {
        assert!(Cli::try_parse_from(["govrun", "--auto"]).unwrap().auto);
        assert!(
            Cli::try_parse_from(["govrun", "--auto-approve"])
                .unwrap()
                .auto
        );
        assert!(
            Cli::try_parse_from(["govrun", "harness", "--auto"])
                .unwrap()
                .auto
        );
        assert!(!Cli::try_parse_from(["govrun"]).unwrap().auto);
    }

    #[test]
    fn the_view_reads_the_gates_own_rule_names() {
        assert_eq!(govrun_view::FLOOR_RULE, govrun_govern::FLOOR_RULE);
        assert_eq!(
            govrun_view::AUTO_APPROVE_RULE,
            govrun_govern::AUTO_APPROVE_RULE
        );
        // The view's floor row and the harness's are the same words.
        let c = govrun_govern::floor::Category::SecretExfiltration;
        let what = format!("block · {}: x", c.name());
        assert_eq!(
            govrun_view::floor_row(&what).unwrap().text(),
            govrun_govern::floor_row(c)
        );
    }

    #[test]
    fn an_exported_auto_variable_alone_turns_nothing_on() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(launcher_auto(&env(&[("GOVRUN_AUTO_APPROVE", "1")])), None);
        assert_eq!(launcher_auto(&env(&[("GOVRUN_HOSTED_HINT", "1")])), None);
        assert_eq!(
            launcher_auto(&env(&[
                ("GOVRUN_AUTO_APPROVE", "1"),
                ("GOVRUN_HOSTED_HINT", "1"),
            ])),
            Some(true)
        );
        assert_eq!(
            launcher_auto(&env(&[
                ("GOVRUN_AUTO_APPROVE", "0"),
                ("GOVRUN_HOSTED_HINT", "1"),
            ])),
            Some(false),
            "--manual from the launcher"
        );
        assert_eq!(govrun_view::AUTO_APPROVE_ENV, "GOVRUN_AUTO_APPROVE");
        assert_eq!(govrun_view::HOSTED_HINT_ENV, "GOVRUN_HOSTED_HINT");
        assert_eq!(govrun_view::AUTO_RULE, govrun_govern::AUTO_RULE);
        // The launcher and the harness word a user-run floor ask alike.
        let c = govrun_govern::floor::Category::Privilege;
        assert_eq!(
            govrun_view::floor_row("flag · privilege: sudo")
                .unwrap()
                .text(),
            govrun_govern::floor_row_flagged(c)
        );
    }
}
