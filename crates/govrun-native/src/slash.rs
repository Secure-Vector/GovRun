//! The pane's slash commands.

/// The welcome block's command list and the head of `/help`: the
/// governance, model, approval, learning, cost and keys entry points.
pub const CTA: [(&str, &str); 6] = [
    (
        "g",
        "governance · what ran, what was recorded or blocked, cost, context",
    ),
    ("/model", "pick a model"),
    (
        "/mode",
        "approval: observe · enforce (record only, or ask before risky calls)",
    ),
    (
        "/learn",
        "token optimisation · learn from past sessions and propose savings",
    ),
    ("/cost", "tokens and spend this session"),
    ("?", "every key"),
];

/// Every command, with its one-line help, in the order `/help` lists them
/// (the [`CTA`] ones first).
pub const COMMANDS: &[(&str, &str)] = &[
    (
        "/model",
        "pick a model, arrows move, type to filter · /model cost show|update|reset|list",
    ),
    ("/provider", "pick the provider, then a model"),
    ("/decide", DECIDE_LINE),
    ("/mode", "observe or enforce: /mode observe|enforce"),
    (
        "/auto",
        "auto-approve, on by default: /auto on|off · /help auto lists what still asks",
    ),
    ("/manual", "turn auto-approve off: asks wait for you"),
    (
        "/effort",
        "reasoning effort for this session: /effort low|medium|high|max|off",
    ),
    (
        "/learn",
        "learn from past sessions and propose savings (apply N, deep, record)",
    ),
    ("/cost", "tokens and spend this session"),
    (
        "/prices",
        "check model prices against the published price file: /prices [all|<provider> ...|reset|show]",
    ),
    ("/app", govrun_tui::brand::APP_COMMAND_HELP),
    (
        "/receipt",
        "what this session did, decided, cost, saved and learned; y copies it",
    ),
    (
        "/budget",
        "the spend limits and the spend against them: /budget <usd> or /budget off for this session",
    ),
    (
        "/limit",
        "stop this session after a stretch with no activity: /limit idle <N>m or /limit idle off",
    ),
    (
        "/queue",
        "tasks that run one after the other, each its own turn: /queue <task>, start, stop, drop <n>, clear",
    ),
    (
        "/goal",
        "keep taking turns until a goal is met: /goal <text> --check \"<command>\", /goal, /goal off",
    ),
    (
        "/schedule-task",
        "send a prompt on a timer while this session is open: /schedule-task every 5m <prompt>, list, stop <id>",
    ),
    (
        "/rate",
        "rate the last finished task for the learning record: /rate 1 bad, 2 ok, 3 good",
    ),
    ("/brief", "show the project brief (.govrun/brief.md)"),
    (
        "/memory",
        "list the facts remembered for this repository and who saved each · forget <id>",
    ),
    ("/compact", "fold older turns now · auto on|off|<N>%"),
    ("/clear", "start a fresh context here (alias /reset)"),
    ("/resume", "list earlier sessions in this repository"),
    ("/audit", "the audit file and its last 10 events"),
    ("/agents", "the subagents of this session: answers, stop"),
    ("/run", "run a plan: /run <name> <goal>, or list the plans"),
    (
        "/context",
        "the context strategist's counts and last decisions",
    ),
    (
        "/precedent",
        "similar past tasks: what they read and what was blocked",
    ),
    (
        "/lessons",
        "what past sessions in this repo taught: blocks, failures, refusals",
    ),
    ("/notes", "the session's working notes"),
    (
        "/hooks",
        "the hooks that run around tool calls, and their last outcome",
    ),
    ("/mcp", "the MCP servers, their tools and state"),
    (
        "/roots",
        "the folders and sites the agent may reach: /roots forget drops this session's grants",
    ),
    (
        "/egress",
        "the hosts bash may reach without asking, and what this repository proposes: /egress confirm applies its proposals here",
    ),
    (
        "/behaviour",
        "the fixed rules that catch common model mistakes, each one's setting and today's triggers",
    ),
    (
        "/permissions",
        "allow, ask or deny per tool for this session: /permissions <tool> allow|ask|deny|reset",
    ),
    (
        "/remote",
        "answer asks from your phone: /remote status|on|off|setup (on and off for this session)",
    ),
    (
        "/add-dir",
        "let the agent read and write another folder this session: /add-dir <path>",
    ),
    (
        "/cd",
        "move the session to another folder: /cd <path> ends this session and starts a new one there; /cd alone shows where it is",
    ),
    (
        "/undo",
        "take back the agent's last file change: /undo, or /undo <n> for the n-th most recent",
    ),
    (
        "/checkpoints",
        "the agent's file changes this session that /undo can take back",
    ),
    (
        "/rewind",
        "go back to before turn N: files, transcript and the model's memory · /rewind lists turns",
    ),
    (
        "/jobs",
        "the commands the agent left running: /jobs read <id>, /jobs stop <id>",
    ),
    ("/copy", "copy the last answer: /copy all, /copy <n>"),
    (
        "/history",
        "input history: /history clear forgets what you typed before",
    ),
    (
        "/notify",
        "the bell and desktop notice when a turn ends or an approval waits: /notify on|off, saved to your config",
    ),
    (
        "/voice",
        "talk instead of typing: hold space, words land in the input (runs on this machine): /voice on|tap|off, saved to your config",
    ),
    (
        "/mouse",
        "release the mouse to select text with the terminal: /mouse off|on",
    ),
    (
        "/transcript",
        "how tool calls show: /transcript quiet (the words and one line per run of calls) or rows (every call inline), saved to your config; bare, the mode now",
    ),
    ("/gc", "tidy the harness's stored notes"),
    (
        "/screens",
        "the terminals showing this session, and how to attach one",
    ),
    (
        "/launcher",
        "on|off|status: on turns this terminal into the launcher with this session as the first tile (a new terminal when this one is small); off goes back to the harness alone",
    ),
    ("/help", "list these commands"),
    ("/quit", "end the session"),
];

/// The palette's four groups, every command in [`COMMANDS`] in one of
/// them: Start, See, Manage, Leave.
pub const PALETTE_GROUPS: &[(&str, &[&str])] = &[
    (
        "Start",
        &[
            "/model",
            "/provider",
            "/effort",
            "/mode",
            "/auto",
            "/manual",
            "/permissions",
            "/add-dir",
            "/cd",
        ],
    ),
    (
        "See",
        &[
            "/cost",
            "/prices",
            "/app",
            "/receipt",
            "/rate",
            "/budget",
            "/limit",
            "/context",
            "/audit",
            "/agents",
            "/jobs",
            "/brief",
            "/screens",
            "/hooks",
            "/mcp",
            "/roots",
            "/egress",
            "/behaviour",
            "/remote",
            "/decide",
        ],
    ),
    (
        "Manage",
        &[
            "/compact",
            "/clear",
            "/resume",
            "/learn",
            "/precedent",
            "/lessons",
            "/notes",
            "/memory",
            "/run",
            "/queue",
            "/goal",
            "/gc",
            "/launcher",
            "/copy",
            "/mouse",
            "/transcript",
            "/undo",
            "/checkpoints",
        ],
    ),
    (
        "Leave",
        &[
            "/help",
            "/history",
            "/notify",
            "/voice",
            "/rewind",
            // Here, not under Manage: `/help`'s compact list keeps to ten
            // rows at 80 columns.
            "/schedule-task",
            "/quit",
        ],
    ),
];

/// A parsed slash command.
/// What `/undo` takes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoArg {
    /// The newest agent change not undone.
    Newest,
    /// The n-th most recent agent change.
    Nth(usize),
    /// `u<j>`: the j-th undo of the session, taken back.
    Undo(usize),
}

/// What `/voice` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceArg {
    /// Bare: on when off, off when on.
    Toggle,
    /// On, Space held talks.
    Hold,
    /// On, Space tapped starts and stops.
    Tap,
    Off,
}

/// `/help decide`'s second line: what `/decide review` does.
pub const DECIDE_REVIEW_HELP: &str = "  /decide review on|off · acting steps wait until the agent asks the decision model · advice only, off by default";

/// The palette's, `?`'s and the `/decide` card's line for `/decide`.
pub const DECIDE_LINE: &str = "ask a decision model (Jev or GPT-6 Luna) one question; it answers with a choice, yes/no or a score, never text";

/// What `/decide model|test|off|delegate|confirm` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionArg {
    /// `/decide model`: the decision list (GPT-6 Luna, Jev, off).
    List,
    /// `/decide off`: clears the slot.
    Off,
    /// `/decide test`: one fixed question to the decision model.
    Test,
    /// `/decide model <id>`: picks a decision model by id.
    Pick(String),
    /// `/decide delegate [annotate|low|medium]`: what the decision model
    /// may do with asks; alone it opens the delegation card.
    Delegate(Option<String>),
    /// `/decide confirm`: lets a decision model the repository's policy
    /// named be asked, for this repository.
    Confirm,
    /// `/decide review [on|off]`: the agent checks with the decision model
    /// before steps that act outside; alone it prints the state.
    Review(Option<String>),
}

/// `/decide model|test|off|delegate|confirm …`: the slot's words, when
/// `arg` (the words after `/decide`, no `|` in them) starts with one.
fn decision_words(arg: &str) -> Option<DecisionArg> {
    if arg.contains('|') {
        return None;
    }
    let (word, rest) = match arg.split_once(char::is_whitespace) {
        Some((w, r)) => (w, r.trim()),
        None => (arg, ""),
    };
    // An id or a level is one word of id characters: more words, or a
    // `?`, are a question without its `|`, and the usage line says how to
    // write it.
    let id_like = |w: &str| {
        w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '/'))
    };
    if rest.split_whitespace().count() > 1 || !id_like(rest) {
        return None;
    }
    let rest = (!rest.is_empty()).then(|| rest.to_string());
    Some(match (word, rest) {
        ("model", None) => DecisionArg::List,
        ("model", Some(id)) => DecisionArg::Pick(id),
        ("off", None) => DecisionArg::Off,
        ("test", None) => DecisionArg::Test,
        ("confirm", None) => DecisionArg::Confirm,
        ("delegate", rest) => DecisionArg::Delegate(rest),
        ("review", rest) => DecisionArg::Review(rest),
        _ => return None,
    })
}

/// What `/decide` judges: what the user names after `@`, else the
/// conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecideState {
    /// Nothing named: the last 12 user lines and the last 3 agent lines.
    Transcript,
    /// `@file <path>`: the file's text (inside the start folder).
    File(String),
    /// `@diff`: the working tree's diff.
    Diff,
    /// `@last`: the last tool result's text.
    Last,
    /// `@paste`: the next bracketed paste (the clipboard is never read).
    Paste,
}

/// `/decide <question> | <form> [@file <path>|@diff|@last|@paste]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideArg {
    pub question: String,
    pub form: govrun_govern::decided::Form,
    pub state: DecideState,
}

/// The line a `/decide` the parser cannot read shows.
pub const DECIDE_USAGE: &str = "/decide <question> | a, b, c (a choice) · yes/no · low .. high (a score), then @file <path>, @diff, @last or @paste";

/// Parses the words after `/decide`.
pub fn parse_decide(arg: Option<&str>) -> Result<DecideArg, String> {
    use govrun_govern::decided::Form;
    let usage = |why: &str| {
        if why.is_empty() {
            DECIDE_USAGE.to_string()
        } else {
            format!("{why} · {DECIDE_USAGE}")
        }
    };
    let rest = arg.map(str::trim).unwrap_or_default();
    let Some(pipe) = rest.find('|') else {
        return Err(usage(""));
    };
    // The state marker: the first `@file`, `@diff`, `@last` or `@paste`
    // word after the `|`.
    let mut cut = rest.len();
    let mut state = DecideState::Transcript;
    let tail = &rest[pipe..];
    for (i, _) in tail.match_indices('@') {
        let at = pipe + i;
        if at > 0 && !rest[..at].ends_with(char::is_whitespace) && !rest[..at].ends_with('|') {
            continue;
        }
        let word_end = rest[at..]
            .find(char::is_whitespace)
            .map_or(rest.len(), |e| at + e);
        let after = rest[word_end..].trim();
        let s = match &rest[at..word_end] {
            "@file" if after.is_empty() => return Err(usage("@file needs a path")),
            "@file" => DecideState::File(after.to_string()),
            "@diff" | "@last" | "@paste" if !after.is_empty() => {
                return Err(usage(&format!(
                    "nothing goes after {}",
                    &rest[at..word_end]
                )));
            }
            "@diff" => DecideState::Diff,
            "@last" => DecideState::Last,
            "@paste" => DecideState::Paste,
            _ => continue,
        };
        state = s;
        cut = at;
        break;
    }
    let question = rest[..pipe].trim();
    if question.is_empty() {
        return Err(usage("the question is empty"));
    }
    let spec = rest[pipe + 1..cut].trim();
    let lower = spec.to_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let words = |t: &str| -> Vec<String> {
        t.split(',')
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let form = if compact == "yes/no" {
        Form::YesNo
    } else if spec.contains(" .. ") {
        // ` .. ` with spaces: `v1..v2` stays one option.
        Form::Score(words(&spec.replace(" .. ", ",")))
    } else {
        Form::Choice(words(spec))
    };
    form.check().map_err(|e| usage(&e))?;
    Ok(DecideArg {
        question: question.to_string(),
        form,
        state,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    Brief,
    /// `/decide <question> | <form> [@…]`, or why it could not be read.
    Decide(Result<DecideArg, String>),
    /// `/decide` alone: the card that writes the question row by row.
    DecideCard,
    /// `/decide model [<id>]`, `/decide off|test|delegate|confirm`.
    Decision(DecisionArg),
    /// `/receipt`: the session's receipt.
    Receipt,
    /// `/queue`, `/queue <task>`, `/queue start|stop|clear|drop <n>`: the
    /// words after `/queue` (see [`crate::queue::parse`]).
    Queue(Option<String>),
    /// `/goal <text> [--check "<command>"] [--max-turns N] [--max-usd X]`,
    /// `/goal`, `/goal off`: the words after `/goal` (see
    /// [`crate::goal::parse`]).
    Goal(Option<String>),
    /// `/schedule-task …`: the words after it (see
    /// [`crate::schedule::parse`]).
    Schedule(Option<String>),
    Memory,
    /// `/memory forget <id>`: retracts one fact, as `x` on the list does.
    MemoryForget(String),
    Compact,
    /// `/clear` (alias `/reset`): ends this session and starts a fresh
    /// one in the same terminal.
    Clear,
    Model(Option<String>),
    /// `/model confirm`: the model or provider the repository's policy
    /// names is used from now on, in this repository.
    ModelConfirm,
    /// `/model cost show|update|reset|list`: the catalog prices and the
    /// user's corrections.
    ModelCost(crate::model_cost::CostArg),
    /// `/prices`: the price check, `all`, providers, `reset`, `show`.
    Prices(crate::prices_pane::PricesArg),
    /// `/provider`: the provider list.
    Provider,
    /// `/compact dry`, `/compact keep <topic>`, `/compact auto <pct>`.
    CompactWith(CompactArg),
    /// `/mode`, `/mode observe`, `/mode enforce`: `Some(true)` enforces.
    Mode(Option<bool>),
    /// `/effort` opens the list (`None`); `/effort <word>` sets the level
    /// (`Some(None)` for `off`: the provider's own default).
    Effort(Option<Option<govrun_provider::Effort>>),
    Learn,
    /// `/learn record`: the learning record.
    LearnRecord,
    /// `/rate 1|2|3`.
    Rate(Option<String>),
    /// `/learn apply 1,3`.
    LearnApply(Vec<usize>),
    /// `/learn deep`.
    LearnDeep,
    Agents,
    /// `/run`, `/run <name> <goal>`.
    Run(Option<(String, String)>),
    Context,
    Precedent,
    /// `/lessons`: the lessons past sessions left, as a plain list.
    Lessons,
    Notes,
    Cost,
    /// `/app` shows the app card; `/app retry` (`true`) looks for the app
    /// at once.
    App(bool),
    /// `/budget` shows the limits; `/budget <usd>` or `/budget off` sets
    /// this session's.
    Budget(Option<BudgetArg>),
    /// `/limit` shows the session's idle limit; `/limit idle <N>m` or
    /// `/limit idle off` sets it for this session.
    Limit(Option<std::time::Duration>, bool),
    Resume,
    Audit,
    Gc,
    /// `/screens`: the terminals attached to this session.
    Screens,
    /// `/launcher` or `/launcher on`: this terminal grows into the
    /// launcher (a new terminal window when it is small).
    Launcher,
    /// `/launcher off`: the launcher this terminal grew into lets go of it.
    LauncherOff,
    /// `/launcher status`: which mode this terminal is in.
    LauncherStatus,
    /// `/hooks`: the hooks and their last outcome.
    Hooks,
    /// `/hooks approve <name>`: approve a hook the agent proposed.
    HooksApprove(String),
    /// `/mcp`: the MCP servers.
    Mcp,
    /// `/mcp add|remove|enable|disable|test …`.
    McpDo(McpArg),
    /// `/auto on|off` (`None` shows the state); `/manual` is off.
    Auto(Option<bool>),
    /// `/roots`; `true` for `/roots forget`.
    Roots(bool),
    /// `/egress`; `true` for `/egress confirm` (the repository's proposed
    /// `[egress] allow` and `[floor] acknowledged` apply here).
    Egress(bool),
    /// `/behaviour`: the behaviour rules, their settings and today's
    /// trigger counts.
    Behaviour,
    /// `/remote status|on|off|setup` (bare `/remote` is status).
    Remote(RemoteArg),
    /// `/permissions` lists (`None`); `/permissions <tool> <setting>`
    /// sets one for the session.
    Permissions(Option<(String, PermArg)>),
    /// `/add-dir <path>`: a folder the agent may read and write for the
    /// session, after the user confirms it.
    AddDir(String),
    /// `/cd <path>`: the user moves the session to another folder (a new
    /// session there, after the user confirms it); `/cd` alone shows the
    /// workspace and the readable folders. A user command only: the agent
    /// has no tool that reaches it.
    Cd(Option<String>),
    /// `/undo` (the latest agent change not undone), `/undo <n>` (the
    /// n-th most recent agent change), `/undo u<j>` (takes an undo back).
    Undo(UndoArg),
    /// `/checkpoints`: the session's file changes.
    Checkpoints,
    /// `/rewind` lists this run's recent turns; `/rewind <n>` goes back to
    /// before turn n: its files, the transcript and the model's memory.
    Rewind(Option<u32>),
    /// `/jobs` lists the session's jobs; `/jobs read <id>` shows one's
    /// tail; `/jobs stop <id>` ends one.
    Jobs(JobsArg),
    /// `/copy`, `/copy all`, `/copy <n>`.
    Copy(CopyArg),
    /// `/history clear`: forget the saved input history.
    History(bool),
    /// `/mouse on|off`: `true` captures the mouse; `None` shows the state.
    Mouse(Option<bool>),
    /// `/notify on|off`: the bell and the desktop notice; `None` shows the
    /// state.
    Notify(Option<bool>),
    /// `/transcript quiet|rows`: `Some(true)` shows every tool call as a
    /// row; `None` shows the setting.
    Transcript(Option<bool>),
    /// `/voice`, `/voice hold|tap|off`.
    Voice(VoiceArg),
    /// `/help`, or `/help <command>` (`Some`, the name as typed).
    Help(Option<String>),
    Quit,
}

/// `/jobs`'s argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobsArg {
    List,
    Read(String),
    Stop(String),
}

/// `/jobs`, `/jobs read <id>`, `/jobs stop <id>`.
pub fn parse_jobs(arg: Option<&str>) -> Result<JobsArg, String> {
    let Some(arg) = arg else {
        return Ok(JobsArg::List);
    };
    let (word, id) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
    let id = id.trim();
    match (word, id.is_empty()) {
        ("read", false) => Ok(JobsArg::Read(id.to_string())),
        ("stop", false) => Ok(JobsArg::Stop(id.to_string())),
        ("read" | "stop", true) => Err(format!("/jobs {word} takes an id: /jobs {word} j1")),
        _ => Err(format!(
            "unknown /jobs {word} · /jobs, /jobs read <id> or /jobs stop <id>"
        )),
    }
}

/// `/remote`'s argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteArg {
    Status,
    On,
    Off,
    Setup,
}

/// A `/permissions <tool>` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermArg {
    Allow,
    Ask,
    Deny,
    /// Drops the session setting.
    Reset,
}

/// The usage line `/permissions` answers a bad argument with.
pub const PERMISSIONS_USAGE: &str = "/permissions, or /permissions <tool> allow|ask|deny|reset (a tool name, mcp:<server>, or bash:<Shape>[@<target>] allow|reset)";

/// What `/gc` says until the harness's sensors land.
pub const GC_NOT_YET: &str = "gc: not in this build yet";

/// Parses `/name [arg]`. Unknown names say so and point at `/help`.
/// What `/mcp <verb>` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpArg {
    /// Write the server into the user config, start it, show its tools.
    Add {
        name: String,
        def: govrun_core::ext::McpDef,
    },
    Remove(String),
    Enable(String),
    Disable(String),
    /// Approve a server the agent proposed from the session (or one
    /// approved in a terminal since the session started) and start it.
    Approve(String),
    /// Initialise and list the tools; no tool call.
    Test(String),
}

/// `/mcp`'s usage line.
pub const MCP_USAGE: &str = "/mcp add <name> <command…> · /mcp add <name> --url https://… [--header-env VAR] [--tools glob] · /mcp remove|enable|disable|approve|test <name>";

/// `/mcp <verb> …`. For `add`: `--url`, `--env VAR`, `--header-env VAR`
/// and `--tools glob` (each repeatable, or comma-separated) before the
/// command; the first other word (or the words after `--`) is the
/// program and its arguments.
pub fn parse_mcp(arg: &str) -> Result<McpArg, String> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let name = |i: usize| -> Result<String, String> {
        match (words.get(i), words.get(i + 1)) {
            (Some(n), None) => Ok(n.to_string()),
            _ => Err(MCP_USAGE.to_string()),
        }
    };
    match words.first().copied() {
        Some("remove") => Ok(McpArg::Remove(name(1)?)),
        Some("enable") => Ok(McpArg::Enable(name(1)?)),
        Some("disable") => Ok(McpArg::Disable(name(1)?)),
        Some("test") => Ok(McpArg::Test(name(1)?)),
        Some("approve") => Ok(McpArg::Approve(name(1)?)),
        Some("add") => {
            let Some(server) = words.get(1).filter(|n| !n.starts_with("--")) else {
                return Err(MCP_USAGE.to_string());
            };
            let mut def = govrun_core::ext::McpDef::default();
            let mut i = 2;
            let list = |v: &str| -> Vec<String> {
                v.split(',')
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            while let Some(w) = words.get(i) {
                let value = words.get(i + 1).copied();
                match *w {
                    "--" => {
                        i += 1;
                        break;
                    }
                    "--url" | "--env" | "--header-env" | "--tools" | "--tool" => {
                        let Some(v) = value else {
                            return Err(format!("{w} needs a value · {MCP_USAGE}"));
                        };
                        match *w {
                            "--url" => def.url = Some(v.to_string()),
                            "--env" => def.env.extend(list(v)),
                            "--header-env" => def.headers_env.extend(list(v)),
                            _ => def.tools.extend(list(v)),
                        }
                        i += 2;
                    }
                    f if f.starts_with("--") && def.command.is_empty() && i == 2 => {
                        return Err(format!("unknown {f} · {MCP_USAGE}"));
                    }
                    _ => break,
                }
            }
            def.command = words[i.min(words.len())..]
                .iter()
                .map(|w| w.to_string())
                .collect();
            def.check()?;
            Ok(McpArg::Add {
                name: server.to_string(),
                def,
            })
        }
        _ => Err(MCP_USAGE.to_string()),
    }
}

pub fn parse(input: &str) -> Result<Slash, String> {
    let input = input.trim();
    let (name, arg) = match input.split_once(char::is_whitespace) {
        Some((n, a)) => (n, Some(a.trim()).filter(|a| !a.is_empty())),
        None => (input, None),
    };
    Ok(match name {
        "/brief" => Slash::Brief,
        "/decide" if arg.is_none() => Slash::DecideCard,
        "/decide" => match arg.and_then(decision_words) {
            Some(d) => Slash::Decision(d),
            None => Slash::Decide(parse_decide(arg)),
        },
        "/memory" => match arg.and_then(|a| a.strip_prefix("forget")) {
            Some(id) if !id.trim().is_empty() => Slash::MemoryForget(id.trim().to_string()),
            _ => Slash::Memory,
        },
        "/model" => match arg.and_then(|a| a.strip_prefix("cost")) {
            Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => {
                Slash::ModelCost(crate::model_cost::parse(rest)?)
            }
            _ if arg == Some("confirm") => Slash::ModelConfirm,
            _ => Slash::Model(arg.map(str::to_string)),
        },
        "/mode" => Slash::Mode(match arg {
            None => None,
            Some("observe" | "auto") => Some(false),
            Some("enforce" | "manual") => Some(true),
            Some(other) => {
                return Err(format!(
                    "unknown mode {other} · /mode observe or /mode enforce"
                ));
            }
        }),
        "/effort" => Slash::Effort(match arg {
            None => None,
            Some("off" | "default") => Some(None),
            Some(word) => Some(Some(word.parse().map_err(|_| {
                format!("unknown effort {word} · /effort low, medium, high, max or off")
            })?)),
        }),
        "/learn" => match arg {
            None => Slash::Learn,
            Some("deep") => Slash::LearnDeep,
            Some("record") => Slash::LearnRecord,
            Some(a) => {
                let nums = a
                    .strip_prefix("apply")
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| "learn takes apply <numbers>, deep or record".to_string())?;
                let picked: Result<Vec<usize>, _> = nums
                    .split([',', ' '])
                    .filter(|x| !x.is_empty())
                    .map(|x| x.parse::<usize>())
                    .collect();
                Slash::LearnApply(
                    picked.map_err(|_| "apply takes numbers: /learn apply 1,3".to_string())?,
                )
            }
        },
        "/agents" => Slash::Agents,
        "/context" => Slash::Context,
        "/precedent" => Slash::Precedent,
        "/lessons" => Slash::Lessons,
        "/notes" => Slash::Notes,
        "/run" => match arg {
            None => Slash::Run(None),
            Some(a) => {
                let (name, goal) = a.split_once(char::is_whitespace).unwrap_or((a, ""));
                if goal.trim().is_empty() {
                    return Err(format!("run takes a goal: /run {name} <goal>"));
                }
                Slash::Run(Some((name.to_string(), goal.trim().to_string())))
            }
        },
        "/provider" => Slash::Provider,
        "/clear" | "/reset" if arg.is_none() => Slash::Clear,
        "/clear" | "/reset" => {
            return Err(format!(
                "{name} takes no argument · it starts a fresh context"
            ));
        }
        "/compact" if arg.is_none() => Slash::Compact,
        "/compact" => {
            let a = arg.unwrap_or_default();
            let (verb, rest) = a.split_once(char::is_whitespace).unwrap_or((a, ""));
            let rest = rest.trim();
            Slash::CompactWith(match verb {
                "dry" => CompactArg::Dry,
                "keep" if !rest.is_empty() => CompactArg::Keep(rest.to_string()),
                "auto" => {
                    let mut save = false;
                    let mut word = "";
                    for w in rest.split_whitespace() {
                        if w == "--save" {
                            save = true;
                        } else if word.is_empty() {
                            word = w;
                        } else {
                            return Err(COMPACT_AUTO_USAGE.to_string());
                        }
                    }
                    let what = match word {
                        "" => AutoArg::Show,
                        "on" => AutoArg::On,
                        "off" => AutoArg::Off,
                        n => AutoArg::Pct(
                            n.trim_end_matches('%')
                                .parse()
                                .map_err(|_| COMPACT_AUTO_USAGE.to_string())?,
                        ),
                    };
                    if save && what == AutoArg::Show {
                        return Err(COMPACT_AUTO_USAGE.to_string());
                    }
                    CompactArg::Auto(what, save)
                }
                _ => {
                    return Err(
                        "compact takes dry, keep <topic> or auto (on, off, <N>%)".to_string()
                    );
                }
            })
        }
        "/cost" => Slash::Cost,
        "/prices" => Slash::Prices(crate::prices_pane::parse(arg)),
        "/app" => match arg {
            None => Slash::App(false),
            Some("retry") => Slash::App(true),
            Some(a) => return Err(format!("unknown /app {a} · /app or /app retry")),
        },
        "/receipt" => Slash::Receipt,
        "/queue" => Slash::Queue(arg.map(str::to_string)),
        "/goal" => Slash::Goal(arg.map(str::to_string)),
        "/schedule-task" => Slash::Schedule(arg.map(str::to_string)),
        "/rate" => Slash::Rate(arg.map(str::to_string)),
        "/budget" => Slash::Budget(match arg {
            None => None,
            Some("off") => Some(BudgetArg::Off),
            Some(a) => Some(BudgetArg::Usd(
                a.trim_start_matches('$')
                    .parse::<f64>()
                    .ok()
                    .and_then(govrun_core::budget::micro_from_usd)
                    .ok_or_else(|| format!("unknown /budget {a} · {BUDGET_USAGE}"))?,
            )),
        }),
        // The bool says whether the argument set the limit (`Duration`
        // None then means off); `/limit` alone only shows it.
        "/limit" => match arg {
            None => Slash::Limit(None, false),
            Some(a) => match a.split_once(char::is_whitespace) {
                Some((w, v)) if w.eq_ignore_ascii_case("idle") => {
                    Slash::Limit(govrun_core::limits::parse_idle_arg(v)?, true)
                }
                _ => return Err(LIMIT_USAGE.to_string()),
            },
        },
        "/resume" => Slash::Resume,
        "/audit" => Slash::Audit,
        "/gc" => Slash::Gc,
        "/screens" => Slash::Screens,
        "/launcher" => match arg {
            None | Some("on") => Slash::Launcher,
            Some("off") => Slash::LauncherOff,
            Some("status") => Slash::LauncherStatus,
            Some(a) => {
                return Err(format!(
                    "unknown /launcher {a} · /launcher on, off or status"
                ));
            }
        },
        "/hooks" => match arg
            .map(|a| a.split_whitespace().collect::<Vec<_>>())
            .as_deref()
        {
            None => Slash::Hooks,
            Some(["approve", name]) => Slash::HooksApprove(name.to_string()),
            Some(_) => return Err("/hooks, or /hooks approve <name>".to_string()),
        },
        "/mcp" => match arg {
            None => Slash::Mcp,
            Some(a) => Slash::McpDo(parse_mcp(a)?),
        },
        "/auto" => Slash::Auto(match arg {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(other) => return Err(format!("unknown /auto {other} · /auto on or /auto off")),
        }),
        "/manual" => Slash::Auto(Some(false)),
        "/roots" => match arg {
            None => Slash::Roots(false),
            Some("forget") => Slash::Roots(true),
            Some(other) => return Err(format!("unknown /roots {other} · /roots or /roots forget")),
        },
        "/behaviour" | "/behavior" => Slash::Behaviour,
        "/egress" => match arg {
            None => Slash::Egress(false),
            Some("confirm") => Slash::Egress(true),
            Some(other) => {
                return Err(format!(
                    "unknown /egress {other} · /egress or /egress confirm"
                ));
            }
        },
        "/permissions" => match arg {
            None => Slash::Permissions(None),
            Some(a) => {
                let words: Vec<&str> = a.split_whitespace().collect();
                let Some((&setting, named)) = words.split_last().filter(|(_, n)| !n.is_empty())
                else {
                    return Err(format!("unknown /permissions {a} · {PERMISSIONS_USAGE}"));
                };
                let tool = named.join(" ");
                let tool = tool.as_str();
                let setting = match setting {
                    "allow" => PermArg::Allow,
                    "ask" => PermArg::Ask,
                    "deny" => PermArg::Deny,
                    "reset" => PermArg::Reset,
                    _ => return Err(format!("unknown /permissions {a} · {PERMISSIONS_USAGE}")),
                };
                // A shell shape a session can allow, as `bash:ForcePush`,
                // `bash:ForcePush@origin/main` or its words (`git push
                // --force`): allow or reset only.
                if let Some((class, scope)) = govrun_govern::parse_grant_key(tool)? {
                    let key = govrun_govern::grant_key(&govrun_govern::ShapeGrant { class, scope });
                    if !matches!(setting, PermArg::Allow | PermArg::Reset) {
                        return Err(format!("{key} takes allow or reset"));
                    }
                    return Ok(Slash::Permissions(Some((key, setting))));
                }
                if named.len() > 1 {
                    return Err(format!("unknown /permissions {a} · {PERMISSIONS_USAGE}"));
                }
                let tool = tool.to_ascii_lowercase();
                let ok = match tool.strip_prefix("mcp:") {
                    Some(server) => !server.is_empty(),
                    None => tool.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                };
                if !ok {
                    return Err(format!("unknown tool {tool} · {PERMISSIONS_USAGE}"));
                }
                Slash::Permissions(Some((tool, setting)))
            }
        },
        // Bare, it answers with its usage.
        "/add-dir" => Slash::AddDir(arg.unwrap_or_default().to_string()),
        "/cd" => Slash::Cd(arg.map(str::to_string)),
        "/undo" => Slash::Undo(match arg {
            None => UndoArg::Newest,
            Some(n) => {
                let taken = n.strip_prefix('u').or_else(|| n.strip_prefix('U'));
                match (taken, n.parse::<usize>()) {
                    (None, Ok(k)) if k >= 1 => UndoArg::Nth(k),
                    (Some(j), _) if j.parse::<usize>().is_ok_and(|j| j >= 1) => {
                        UndoArg::Undo(j.parse().unwrap_or(1))
                    }
                    _ => {
                        return Err(format!(
                            "unknown /undo {n} · /undo, /undo <n> or /undo u<n>"
                        ));
                    }
                }
            }
        }),
        "/checkpoints" => Slash::Checkpoints,
        "/rewind" => Slash::Rewind(match arg {
            None => None,
            Some(n) => match n.parse::<u32>() {
                Ok(n) if n >= 1 => Some(n),
                _ => return Err(format!("unknown /rewind {n} · /rewind or /rewind <turn>")),
            },
        }),
        "/jobs" => Slash::Jobs(parse_jobs(arg)?),
        "/copy" => Slash::Copy(match arg {
            None => CopyArg::Last,
            Some("all") => CopyArg::All,
            Some(n) => match n.parse::<usize>() {
                Ok(k) if k >= 1 => CopyArg::Nth(k),
                _ => return Err(format!("unknown /copy {n} · /copy, /copy all or /copy <n>")),
            },
        }),
        "/history" => match arg {
            None => Slash::History(false),
            Some("clear") => Slash::History(true),
            Some(a) => return Err(format!("unknown /history {a} · /history clear")),
        },
        "/remote" => Slash::Remote(match arg {
            None | Some("status") => RemoteArg::Status,
            Some("on") => RemoteArg::On,
            Some("off") => RemoteArg::Off,
            Some("setup") => RemoteArg::Setup,
            Some(other) => {
                return Err(format!(
                    "unknown /remote {other} · /remote status, on, off or setup"
                ));
            }
        }),
        "/mouse" => Slash::Mouse(match arg {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(other) => return Err(format!("unknown /mouse {other} · /mouse on or /mouse off")),
        }),
        "/voice" => Slash::Voice(match arg {
            None => VoiceArg::Toggle,
            // `hold`: the earlier word, kept working, not listed.
            Some("on" | "hold") => VoiceArg::Hold,
            Some("tap") => VoiceArg::Tap,
            Some("off") => VoiceArg::Off,
            Some(other) => {
                return Err(format!(
                    "unknown /voice {other} · /voice on, /voice tap or /voice off"
                ));
            }
        }),
        "/notify" => Slash::Notify(match arg {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(other) => {
                return Err(format!(
                    "unknown /notify {other} · /notify on or /notify off"
                ));
            }
        }),
        "/transcript" => Slash::Transcript(match arg {
            None => None,
            Some("rows") => Some(true),
            Some("quiet") => Some(false),
            Some(other) => {
                return Err(format!(
                    "unknown /transcript {other} · /transcript quiet or /transcript rows"
                ));
            }
        }),
        "/help" => Slash::Help(arg.map(str::to_string)),
        "/quit" | "/exit" => Slash::Quit,
        other => return Err(format!("unknown command {other} · /help lists them")),
    })
}

/// The commands `prefix` (`/` and the start of a name) could complete to.
pub fn completions(prefix: &str) -> Vec<&'static str> {
    if !prefix.starts_with('/') || prefix.contains(char::is_whitespace) {
        return Vec::new();
    }
    COMMANDS
        .iter()
        .map(|(c, _)| *c)
        .filter(|c| c.starts_with(prefix))
        .collect()
}

/// The commands `prefix` could complete to, most relevant first: the
/// ones used most recently (`mru`, newest last), then the table's order.
pub fn ranked(prefix: &str, mru: &[String]) -> Vec<&'static str> {
    let mut all = completions(prefix);
    let age = |c: &str| mru.iter().rposition(|m| m == c);
    // Stable: ties (never used) keep the table order.
    all.sort_by_key(|c| std::cmp::Reverse(age(c).map(|i| i + 1)));
    all
}

/// An argument word: the word, what it still takes (`<n>`, empty when
/// nothing) and what it does, in one line.
pub type ArgWord = (&'static str, &'static str, &'static str);

/// The words a command or sub-command takes next, by what precedes them
/// (`/mode` takes `observe` or `enforce`). The first word of `/model` is
/// `cost`, whose own words follow. `/permissions <tool>` takes
/// [`PERMISSION_SETTINGS`] (see [`arg_words`]).
pub const ARGS: &[(&str, &[ArgWord])] = &[
    (
        "/prices",
        &[
            ("all", "", "check every provider"),
            ("show", "", "where the prices in use come from"),
            ("reset", "", "put the previous price file back"),
        ],
    ),
    (
        "/mode",
        &[
            ("observe", "", "record only, nothing asks"),
            ("enforce", "", "ask before risky calls"),
        ],
    ),
    (
        "/auto",
        &[
            ("on", "", "approve what policy allows without asking"),
            ("off", "", "every ask waits for you"),
        ],
    ),
    (
        "/effort",
        &[
            ("low", "", "least reasoning"),
            ("medium", "", "more reasoning"),
            ("high", "", "much more reasoning"),
            ("max", "", "the most the model offers"),
            ("off", "", "send nothing, the provider's own"),
        ],
    ),
    (
        "/model",
        &[
            ("cost", "", "the token prices: show, update, reset, list"),
            ("confirm", "", "use the model the repository's policy names"),
        ],
    ),
    (
        "/model cost",
        &[
            ("list", "", "your price corrections"),
            ("show", "<id>", "every price of one model and its source"),
            (
                "update",
                "<id> <in> <out>",
                "set prices, USD per million tokens",
            ),
            ("reset", "<id>", "drop your prices for one model"),
        ],
    ),
    (
        "/decide",
        &[
            (
                "<question>",
                "| <options>",
                "ask the decision model one question",
            ),
            ("model", "", "pick the decision model"),
            ("test", "", "ask it one fixed question"),
            ("off", "", "no decision model"),
            ("delegate", "", "what it may do with asks"),
            ("confirm", "", "allow the model the policy names"),
            ("review", "", "the agent asks it before risky steps"),
        ],
    ),
    (
        "/decide review",
        &[
            ("on", "", "the agent checks with it first"),
            ("off", "", "no review (the default)"),
        ],
    ),
    (
        "/decide delegate",
        &[
            ("annotate", "", "it notes its view, you answer"),
            ("low", "", "it answers low-risk asks"),
            ("medium", "", "it answers low and medium-risk asks"),
        ],
    ),
    (
        "/learn",
        &[
            ("apply", "<numbers>", "apply proposed savings"),
            ("deep", "", "a deeper look at past sessions"),
            ("record", "", "the learning record"),
        ],
    ),
    ("/app", &[("retry", "", "try the app connection again")]),
    (
        "/budget",
        &[
            ("<usd>", "for example 5", "a spend limit for this session"),
            ("off", "", "no spend limit this session"),
        ],
    ),
    (
        "/limit",
        &[("idle", "<N>m|off", "stop after N minutes with no activity")],
    ),
    (
        "/queue",
        &[
            ("<task>", "[--goal <text>]", "add a task to the queue"),
            ("start", "", "run the queued tasks"),
            ("stop", "", "stop after the task running now"),
            ("drop", "<n>", "drop the n-th task"),
            ("clear", "", "drop every task"),
        ],
    ),
    (
        "/goal",
        &[
            (
                "<what to achieve>",
                "--check \"<command>\"",
                "keep working until the check passes",
            ),
            ("off", "", "stop working toward the goal"),
        ],
    ),
    (
        "/schedule-task",
        &[
            (
                "every",
                "<N>s|m|h <prompt>",
                "send a prompt again and again",
            ),
            (
                "in",
                "<N>s|m|h <prompt>",
                "send a prompt once, after a delay",
            ),
            (
                "at",
                "<HH:MM> <prompt>",
                "send a prompt once, at a local time",
            ),
            ("list", "", "the schedules and their next run"),
            ("stop", "<id>|all", "stop one schedule, or all"),
            ("resume", "<id>", "start a paused schedule again"),
        ],
    ),
    (
        "/rate",
        &[("1", "", "bad"), ("2", "", "ok"), ("3", "", "good")],
    ),
    ("/memory", &[("forget", "<id>", "forget one fact")]),
    (
        "/compact",
        &[("auto", "on|off|<N>%", "fold older turns on its own")],
    ),
    (
        "/compact auto",
        &[
            ("<N>%", "for example 60%", "fold when the context passes N%"),
            ("on", "", "fold on its own"),
            ("off", "", "fold only when asked"),
        ],
    ),
    (
        "/mcp",
        &[
            ("add", "<name> <command>", "add a server"),
            ("remove", "<name>", "remove a server"),
            ("enable", "<name>", "turn a server on"),
            ("disable", "<name>", "turn a server off"),
            ("test", "<name>", "start a server and list its tools"),
            ("approve", "<name>", "trust a server the repository adds"),
        ],
    ),
    ("/roots", &[("forget", "", "drop this session's grants")]),
    (
        "/egress",
        &[("confirm", "", "apply the repository's proposals here")],
    ),
    (
        "/permissions",
        &[
            ("bash", "<setting>", "shell commands"),
            ("read", "<setting>", "reading files"),
            ("write", "<setting>", "writing new files"),
            ("edit", "<setting>", "changing files"),
            ("patch", "<setting>", "multi-file patches"),
            ("glob", "<setting>", "finding files by name"),
            ("grep", "<setting>", "searching file contents"),
            ("fetch", "<setting>", "reading web pages"),
            ("search", "<setting>", "web search"),
            ("test", "<setting>", "running the tests"),
        ],
    ),
    (
        "/remote",
        &[
            ("status", "", "is remote approval on"),
            ("on", "", "send asks to your phone this session"),
            ("off", "", "answer asks here only"),
            ("setup", "", "pair a phone"),
        ],
    ),
    (
        "/jobs",
        &[
            ("read", "<id>", "the output of a running command"),
            ("stop", "<id>", "stop a running command"),
        ],
    ),
    (
        "/copy",
        &[
            ("<n>", "1 is the last", "the n-th most recent answer"),
            ("all", "", "the whole conversation"),
        ],
    ),
    ("/history", &[("clear", "", "forget what you typed before")]),
    (
        "/notify",
        &[
            ("on", "", "bell and desktop notice"),
            ("off", "", "no notices"),
        ],
    ),
    (
        "/voice",
        &[
            ("on", "", "hold space a moment and it starts listening"),
            ("tap", "", "tap space to start, tap again to send"),
            ("off", "", "no voice"),
        ],
    ),
    (
        "/mouse",
        &[
            ("on", "", "the harness takes the mouse"),
            ("off", "", "select text with the terminal"),
        ],
    ),
    (
        "/transcript",
        &[
            ("quiet", "", "the model's words only"),
            ("rows", "", "every tool call inline"),
        ],
    ),
    (
        "/launcher",
        &[
            ("on", "", "this terminal becomes the launcher"),
            ("off", "", "back to the harness alone"),
            ("status", "", "is the launcher on"),
        ],
    ),
    (
        "/help",
        &[
            ("<command>", "for example goal", "one command's help"),
            ("all", "", "every command, one line each"),
            ("auto", "", "what auto-approve never answers"),
        ],
    ),
];

/// What `/permissions <tool>` takes.
pub const PERMISSION_SETTINGS: &[ArgWord] = &[
    ("allow", "", "run without asking"),
    ("ask", "", "ask every time"),
    ("deny", "", "never run"),
    ("reset", "", "back to the policy"),
];

/// The argument words that can follow `head` (`/mode`, `/model cost`,
/// `/permissions bash`).
pub fn arg_words(head: &str) -> &'static [ArgWord] {
    if let Some((_, w)) = ARGS.iter().find(|(h, _)| *h == head) {
        return w;
    }
    match head.strip_prefix("/permissions ") {
        Some(tool) if !tool.is_empty() && !tool.contains(char::is_whitespace) => {
            PERMISSION_SETTINGS
        }
        _ => &[],
    }
}

/// What a command takes after its name, shown dim beside it: `[...]`
/// optional, `<...>` needed. Commands not here take nothing.
pub const HINTS: &[(&str, &str)] = &[
    ("/model", "[<name>|confirm|cost]"),
    ("/decide", "[<question>|model|off|delegate]"),
    ("/mode", "[observe|enforce]"),
    ("/auto", "[on|off]"),
    ("/effort", "[low|medium|high|max|off]"),
    ("/learn", "[apply <n>|deep|record]"),
    ("/app", "[retry]"),
    ("/budget", "[<usd>|off]"),
    ("/limit", "[idle <N>m|idle off]"),
    ("/queue", "[<task>|start|stop|drop <n>|clear]"),
    ("/goal", "[<text> --check \"<cmd>\"|off]"),
    (
        "/schedule-task",
        "[every|in|at <when> <prompt>|list|stop <id>]",
    ),
    ("/rate", "[1|2|3]"),
    ("/memory", "[forget <id>]"),
    ("/compact", "[auto on|off|<N>%]"),
    ("/run", "[<plan> <goal>]"),
    ("/mcp", "[add|remove|enable|disable|test <name>]"),
    ("/roots", "[forget]"),
    ("/egress", "[confirm]"),
    ("/permissions", "[<tool> allow|ask|deny|reset]"),
    ("/remote", "[status|on|off|setup]"),
    ("/add-dir", "<path>"),
    ("/cd", "[<path>]"),
    ("/undo", "[<n>]"),
    ("/rewind", "[<turn>]"),
    ("/jobs", "[read|stop <id>]"),
    ("/copy", "[all|<n>]"),
    ("/history", "[clear]"),
    ("/notify", "[on|off]"),
    ("/mouse", "[on|off]"),
    ("/voice", "[on|tap|off]"),
    ("/transcript", "[quiet|rows]"),
    ("/launcher", "[on|off|status]"),
    ("/help", "[<command>|all]"),
];

/// [`HINTS`]' line for `cmd`, empty when it takes nothing.
pub fn args_hint(cmd: &str) -> &'static str {
    HINTS
        .iter()
        .find(|(c, _)| *c == cmd)
        .map_or("", |(_, h)| *h)
}

/// `cmd` cannot run without an argument (its hint starts with `<`).
pub fn needs_arg(cmd: &str) -> bool {
    args_hint(cmd).starts_with('<')
}

/// A command's help cut before its usage (`observe or enforce: /mode
/// observe|enforce` is `observe or enforce`): the list shows the usage as
/// its hint.
pub fn short_help(help: &str) -> &str {
    [": /", " · /", "; /", ", /"]
        .iter()
        .filter_map(|m| help.find(m))
        .min()
        .map_or(help, |i| &help[..i])
}

fn mru_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".govrun").join("commands-mru")
}

/// Commands kept in the recently-used list.
pub const MRU_MAX: usize = 50;

/// The recently used commands of a repository, newest last.
pub fn mru_load(root: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(mru_file(root)).unwrap_or_default();
    let mut v: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with('/') && !l.contains(char::is_whitespace))
        .map(str::to_string)
        .collect();
    if v.len() > MRU_MAX {
        v.drain(..v.len() - MRU_MAX);
    }
    v
}

/// Save the list (already capped), mode 0600.
pub fn mru_save(root: &std::path::Path, entries: &[String]) {
    let path = mru_file(root);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut body = entries.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
        {
            let _ = f.write_all(body.as_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::write(&path, body);
    }
}

/// What `/copy` copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyArg {
    /// The last answer.
    Last,
    /// The whole transcript as plain text.
    All,
    /// The n-th answer from the end (1 is the last).
    Nth(usize),
}

/// `/budget`'s argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetArg {
    /// A session limit, in micro-dollars.
    Usd(u64),
    /// No session limit.
    Off,
}

/// How `/limit` is used.
pub const LIMIT_USAGE: &str = "limit: /limit idle <N>m (1 to 1440), /limit idle off, or /limit";
/// How `/budget` is used.
pub const BUDGET_USAGE: &str = "/budget, /budget <usd> or /budget off";

/// `/compact`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactArg {
    Dry,
    Keep(String),
    /// `auto`, `auto on|off|<N>%`, with `--save` (the user config).
    Auto(AutoArg, bool),
}

/// What `/compact auto` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoArg {
    Show,
    On,
    Off,
    Pct(u8),
}

/// How `/compact auto` is used.
pub const COMPACT_AUTO_USAGE: &str =
    "/compact auto, /compact auto on|off|<N>% (add --save to keep it in your config)";

/// What `/learn` says until its wiring lands.
pub const LEARN_NOT_YET: &str = "learn: not in this build yet";

/// `/mode`'s answer: the current mode and what each means.
pub fn mode_lines(enforced: bool) -> Vec<String> {
    vec![
        format!("mode {}", if enforced { "enforce" } else { "observe" }),
        "observe: every call runs and is recorded with its verdict".to_string(),
        "enforce: denied calls stop, asked calls wait for y or n".to_string(),
        "switch with /mode observe or /mode enforce".to_string(),
    ]
}

/// `/help`'s lines: the [`CTA`] entries first, in their order, then the
/// rest of [`COMMANDS`].
pub fn help_lines() -> Vec<String> {
    // The CTA entries first; a slash command there takes its `/help` text.
    fn show(c: &str) -> &str {
        if c == "/model" { "/model [filter]" } else { c }
    }
    let help = |c: &str, cta: &str| {
        COMMANDS
            .iter()
            .find(|(k, _)| *k == c)
            .map_or(cta.to_string(), |(_, h)| h.to_string())
    };
    let rows: Vec<(&str, String)> = CTA
        .iter()
        .map(|(c, h)| (show(c), help(c, h)))
        .chain(
            COMMANDS
                .iter()
                .filter(|(c, _)| !CTA.iter().any(|(k, _)| k == c))
                .map(|(c, h)| (*c, h.to_string())),
        )
        .collect();
    // One column for every description, as wide as the longest command.
    let w = rows
        .iter()
        .map(|(c, _)| c.chars().count())
        .max()
        .unwrap_or(0);
    let mut out: Vec<String> = rows.iter().map(|(c, h)| format!("{c:<w$}  {h}")).collect();
    out.push(format!("govrun launch · {LAUNCH_HELP_LINE}"));
    out
}

/// The last line of the compact `/help`.
pub const HELP_MORE: &str =
    "/help <command> explains one · / opens the palette with every description";

/// The first line of the compact `/help`: the short tagline and the two
/// commands that show the promise.
pub const HELP_LEAD: &str =
    "a governed coding harness. /cost shows what you saved, /undo brings a file back.";

/// The keys line of the compact `/help`.
pub const HELP_KEYS: &str = "Keys · g governance · ? every key";

/// `/help`: one line per palette group (`Start · /model /provider ...`),
/// each wrapped at `width` onto continuation lines indented two spaces,
/// a name never cut; then the keys line and [`HELP_MORE`].
pub fn compact_help(width: usize) -> Vec<String> {
    let width = width.max(20);
    let mut out = Vec::new();
    match HELP_LEAD.split_once(". ") {
        Some((a, b)) if HELP_LEAD.chars().count() > width => {
            out.push(format!("{a}."));
            out.push(b.to_string());
        }
        _ => out.push(HELP_LEAD.to_string()),
    }
    for (group, names) in PALETTE_GROUPS {
        let mut line = format!("{group} ·");
        for name in names.iter() {
            let len = line.chars().count();
            if len + 1 + name.chars().count() > width && line.trim() != format!("{group} ·") {
                out.push(line);
                line = format!("  {name}");
            } else {
                line.push(' ');
                line.push_str(name);
            }
        }
        out.push(line);
    }
    out.push(HELP_KEYS.to_string());
    out.push(HELP_MORE.to_string());
    out
}

/// `/help <command>`: that command's one line, with or without the slash;
/// an unknown name says so.
pub fn help_for(name: &str) -> String {
    let name = name.trim().to_ascii_lowercase();
    let name = if name.starts_with('/') {
        name
    } else {
        format!("/{name}")
    };
    match COMMANDS.iter().find(|(c, _)| *c == name) {
        Some((c, h)) => format!("{c} · {h}"),
        None => "no such command · /help lists them".to_string(),
    }
}

/// What `/help [arg]` shows at `width` columns: no argument, the first
/// screen; `all`, the grouped list of every command; a name, its line.
/// `first` is true for the first screen, whose rows are left to the
/// caller: the pane lays them out at the transcript's width when it draws.
pub fn help_reply(arg: Option<&str>, width: usize) -> (bool, Vec<String>) {
    match arg.map(str::trim) {
        None | Some("") => (true, Vec::new()),
        Some(a) if a.eq_ignore_ascii_case("all") => (false, compact_help(width)),
        Some(a) if a.trim_start_matches('/').eq_ignore_ascii_case("decide") => {
            (false, vec![help_for(a), DECIDE_REVIEW_HELP.to_string()])
        }
        Some(a)
            if matches!(
                a.trim_start_matches('/').to_ascii_lowercase().as_str(),
                "auto" | "manual"
            ) =>
        {
            let mut out = vec![help_for(a), NEVER_AUTO_HEAD.to_string()];
            out.extend(govrun_govern::NEVER_AUTO.iter().map(|l| format!("  {l}")));
            (false, out)
        }
        Some(a) => (false, vec![help_for(a)]),
    }
}

/// `/help auto`'s line over the never-auto list.
pub const NEVER_AUTO_HEAD: &str = "auto-approve never answers these, they always ask:";

/// `/help`'s last entry: the launcher, from outside the harness.
pub const LAUNCH_HELP_LINE: &str =
    "the launcher form; other engines need: govrun config launcher on";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compact_help_fits_eight_rows_at_80_columns_with_every_command_once() {
        // The transcript indents info lines two columns.
        let lines = compact_help(78);
        assert!(lines.len() <= 10, "{lines:#?}");
        for l in &lines {
            assert!(l.chars().count() <= 78, "{l}");
        }
        // The groups' lines (the last line names `/help` as usage).
        let words: Vec<&str> = lines[2..lines.len() - 1]
            .iter()
            .flat_map(|l| l.split_whitespace())
            .collect();
        for (c, _) in COMMANDS {
            assert_eq!(words.iter().filter(|w| *w == c).count(), 1, "{c}");
        }
        assert_eq!(lines[0], "a governed coding harness.");
        assert_eq!(
            lines[1],
            "/cost shows what you saved, /undo brings a file back."
        );
        assert!(lines[2].starts_with("Start · /model /provider"));
        assert_eq!(lines.last().map(String::as_str), Some(HELP_MORE));
        // Continuation lines are indented two spaces; narrow, nothing cut.
        let narrow = compact_help(30);
        for l in &narrow[2..narrow.len() - 2] {
            assert!(l.chars().count() <= 30, "{l}");
        }
        assert!(compact_help(30).iter().any(|l| l.starts_with("  /")));
    }

    #[test]
    fn help_leads_with_the_first_screen_and_all_is_the_grouped_list() {
        let (first, lines) = help_reply(None, 78);
        assert!(first);
        assert!(lines.is_empty(), "the pane lays the first screen out");
        assert!(
            crate::copy::item_text(&crate::pane::Item::Help { collapsed: false })
                .is_some_and(|t| t.contains("/launcher"))
        );
        let (first, all) = help_reply(Some("all"), 78);
        assert!(!first);
        assert_eq!(all, compact_help(78));
        assert_eq!(help_reply(Some("model"), 78).1, vec![help_for("model")]);
        // `/help auto`: the one never-auto list, the gate's own.
        let auto = help_reply(Some("auto"), 78).1;
        assert_eq!(auto[1], NEVER_AUTO_HEAD);
        assert_eq!(auto.len(), 2 + govrun_govern::NEVER_AUTO.len());
        assert!(
            auto.iter().any(|l| l.contains("git push --force")),
            "{auto:#?}"
        );
        assert_eq!(help_reply(Some("/manual"), 78).1[1..], auto[1..]);
    }

    #[test]
    fn help_with_a_name_explains_that_command() {
        let want = "/model · pick a model, arrows move, type to filter · /model cost show|update|reset|list";
        assert_eq!(help_for("/model"), want);
        assert_eq!(help_for("model"), want);
        assert_eq!(help_for("nope"), "no such command · /help lists them");
        assert_eq!(parse("/help model"), Ok(Slash::Help(Some("model".into()))));
        assert_eq!(parse("/help"), Ok(Slash::Help(None)));
    }

    #[test]
    fn parses_the_extension_copy_and_mouse_commands() {
        assert_eq!(parse("/hooks"), Ok(Slash::Hooks));
        assert_eq!(parse("/mcp"), Ok(Slash::Mcp));
        assert_eq!(parse("/auto on"), Ok(Slash::Auto(Some(true))));
        assert_eq!(parse("/auto off"), Ok(Slash::Auto(Some(false))));
        assert_eq!(parse("/manual"), Ok(Slash::Auto(Some(false))));
        assert_eq!(parse("/auto"), Ok(Slash::Auto(None)));
        assert!(parse("/auto maybe").is_err());
        assert_eq!(parse("/copy"), Ok(Slash::Copy(CopyArg::Last)));
        assert_eq!(parse("/history clear"), Ok(Slash::History(true)));
        assert_eq!(parse("/history"), Ok(Slash::History(false)));
        assert_eq!(parse("/notify on"), Ok(Slash::Notify(Some(true))));
        assert_eq!(parse("/notify off"), Ok(Slash::Notify(Some(false))));
        assert_eq!(parse("/notify"), Ok(Slash::Notify(None)));
        assert_eq!(parse("/voice"), Ok(Slash::Voice(VoiceArg::Toggle)));
        assert_eq!(parse("/voice on"), Ok(Slash::Voice(VoiceArg::Hold)));
        assert_eq!(parse("/voice hold"), Ok(Slash::Voice(VoiceArg::Hold)));
        assert_eq!(
            arg_words("/voice").iter().map(|w| w.0).collect::<Vec<_>>(),
            ["on", "tap", "off"]
        );
        assert_eq!(parse("/voice tap"), Ok(Slash::Voice(VoiceArg::Tap)));
        assert_eq!(parse("/voice off"), Ok(Slash::Voice(VoiceArg::Off)));
        assert!(parse("/voice loud").is_err());
        assert!(parse("/notify loud").is_err());
        assert_eq!(
            arg_words("/notify").iter().map(|w| w.0).collect::<Vec<_>>(),
            ["on", "off"]
        );
        assert!(parse("/history x").is_err());
        assert_eq!(parse("/copy all"), Ok(Slash::Copy(CopyArg::All)));
        assert_eq!(parse("/copy 3"), Ok(Slash::Copy(CopyArg::Nth(3))));
        assert!(parse("/copy 0").is_err());
        assert!(parse("/copy x").is_err());
        assert_eq!(parse("/mouse off"), Ok(Slash::Mouse(Some(false))));
        assert_eq!(parse("/mouse on"), Ok(Slash::Mouse(Some(true))));
        assert_eq!(parse("/mouse"), Ok(Slash::Mouse(None)));
        assert!(parse("/mouse x").is_err());
        assert_eq!(parse("/transcript rows"), Ok(Slash::Transcript(Some(true))));
        assert_eq!(
            parse("/transcript quiet"),
            Ok(Slash::Transcript(Some(false)))
        );
        assert_eq!(parse("/transcript"), Ok(Slash::Transcript(None)));
        assert!(parse("/transcript loud").is_err());
        assert_eq!(parse("/roots"), Ok(Slash::Roots(false)));
        assert_eq!(parse("/roots forget"), Ok(Slash::Roots(true)));
        assert_eq!(parse("/egress"), Ok(Slash::Egress(false)));
        assert_eq!(parse("/egress confirm"), Ok(Slash::Egress(true)));
        assert!(parse("/egress yes").is_err());
    }

    #[test]
    fn parses_remote() {
        assert_eq!(parse("/remote"), Ok(Slash::Remote(RemoteArg::Status)));
        assert_eq!(
            parse("/remote status"),
            Ok(Slash::Remote(RemoteArg::Status))
        );
        assert_eq!(parse("/remote on"), Ok(Slash::Remote(RemoteArg::On)));
        assert_eq!(parse("/remote off"), Ok(Slash::Remote(RemoteArg::Off)));
        assert_eq!(parse("/remote setup"), Ok(Slash::Remote(RemoteArg::Setup)));
        assert!(parse("/remote maybe").is_err());
        // First screen only, every form.
        for c in ["/remote", "/remote setup", "/remote on"] {
            assert_eq!(
                crate::screens::refused_slash(c).as_deref(),
                Some("/remote"),
                "{c}"
            );
        }
    }

    #[test]
    fn parses_permissions() {
        assert_eq!(parse("/permissions"), Ok(Slash::Permissions(None)));
        assert_eq!(
            parse("/permissions fetch ask"),
            Ok(Slash::Permissions(Some(("fetch".into(), PermArg::Ask))))
        );
        assert_eq!(
            parse("/permissions Bash deny"),
            Ok(Slash::Permissions(Some(("bash".into(), PermArg::Deny))))
        );
        assert_eq!(
            parse("/permissions mcp:github reset"),
            Ok(Slash::Permissions(Some((
                "mcp:github".into(),
                PermArg::Reset
            ))))
        );
        for bad in [
            "/permissions fetch",
            "/permissions fetch maybe",
            "/permissions fetch ask now",
            "/permissions ../x allow",
            "/permissions mcp: allow",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_every_command_and_rejects_others() {
        assert_eq!(parse("/brief"), Ok(Slash::Brief));
        assert_eq!(
            parse(" /model  claude-opus-5-5 "),
            Ok(Slash::Model(Some("claude-opus-5-5".into())))
        );
        assert_eq!(parse("/model"), Ok(Slash::Model(None)));
        assert_eq!(parse("/model confirm"), Ok(Slash::ModelConfirm));
        assert_eq!(
            parse("/model cost update claude-sonnet-5 3 15"),
            Ok(Slash::ModelCost(crate::model_cost::CostArg::Update(
                "claude-sonnet-5".into(),
                vec![3.0, 15.0]
            )))
        );
        assert_eq!(
            parse("/model cost"),
            Ok(Slash::ModelCost(crate::model_cost::CostArg::List))
        );
        assert!(parse("/model cost update x").is_err());
        // A model whose name starts with `cost` is still a model.
        assert_eq!(
            parse("/model costly-model"),
            Ok(Slash::Model(Some("costly-model".into())))
        );
        assert_eq!(parse("/exit"), Ok(Slash::Quit));
        assert!(parse("/nope").unwrap_err().contains("/help"));
        for (c, _) in COMMANDS {
            assert!(parse(c).is_ok(), "{c}");
        }
    }

    #[test]
    fn prices_parses_its_forms_and_is_listed_everywhere() {
        use crate::prices_pane::PricesArg;
        assert_eq!(parse("/prices"), Ok(Slash::Prices(PricesArg::Ask)));
        assert_eq!(
            parse("/prices all"),
            Ok(Slash::Prices(PricesArg::Check(vec![])))
        );
        assert_eq!(
            parse("/prices openai bedrock"),
            Ok(Slash::Prices(PricesArg::Check(vec![
                "openai".into(),
                "bedrock".into()
            ])))
        );
        assert_eq!(parse("/prices reset"), Ok(Slash::Prices(PricesArg::Reset)));
        assert_eq!(parse("/prices show"), Ok(Slash::Prices(PricesArg::Show)));
        assert!(COMMANDS.iter().any(|(c, _)| *c == "/prices"));
        assert!(PALETTE_GROUPS.iter().any(|(_, cs)| cs.contains(&"/prices")));
        assert!(ARGS.iter().any(|(c, _)| *c == "/prices"));
        assert!(completions("/pri").contains(&"/prices"));
    }

    #[test]
    fn completes_from_a_prefix_and_help_lists_everything() {
        assert_eq!(
            completions("/c"),
            vec![
                "/cost",
                "/compact",
                "/clear",
                "/context",
                "/cd",
                "/checkpoints",
                "/copy"
            ]
        );
        assert_eq!(
            completions("/"),
            COMMANDS.iter().map(|c| c.0).collect::<Vec<_>>()
        );
        assert!(completions("/model x").is_empty());
        assert!(completions("hi").is_empty());
        let help = help_lines();
        let heads: Vec<&str> = help
            .iter()
            .take(6)
            .map(|l| l.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(heads, ["g", "/model", "/mode", "/learn", "/cost", "?"]);
        assert_eq!(help.len(), COMMANDS.len() + 3);
        assert!(
            help.iter()
                .skip(6)
                .take(COMMANDS.len() - 4)
                .all(|l| l.starts_with('/'))
        );
        assert!(
            help.iter().any(
                |l| l.starts_with("/model [filter]  pick a model, arrows move, type to filter")
            )
        );
        assert!(
            help.iter()
                .any(|l| l.starts_with("/provider")
                    && l.ends_with("pick the provider, then a model"))
        );
        assert_eq!(
            help.last().unwrap(),
            "govrun launch · the launcher form; other engines need: govrun config launcher on"
        );
        assert_eq!(parse("/provider"), Ok(Slash::Provider));
        assert_eq!(
            parse("/compact dry"),
            Ok(Slash::CompactWith(CompactArg::Dry))
        );
        assert_eq!(
            parse("/compact keep the auth flow"),
            Ok(Slash::CompactWith(CompactArg::Keep("the auth flow".into())))
        );
        assert_eq!(
            parse("/compact auto 70%"),
            Ok(Slash::CompactWith(CompactArg::Auto(
                AutoArg::Pct(70),
                false
            )))
        );
        assert!(parse("/compact keep").is_err());
        assert_eq!(parse("/clear"), Ok(Slash::Clear));
        assert_eq!(parse(" /reset "), Ok(Slash::Clear));
        assert!(parse("/clear now").is_err());
        assert!(parse("/reset all").is_err());
        assert_eq!(parse("/mode enforce"), Ok(Slash::Mode(Some(true))));
        assert_eq!(parse("/mode observe"), Ok(Slash::Mode(Some(false))));
        assert_eq!(parse("/mode"), Ok(Slash::Mode(None)));
        assert!(parse("/mode loud").is_err());
        assert_eq!(parse("/learn"), Ok(Slash::Learn));
    }

    #[test]
    fn effort_opens_the_list_or_sets_a_level_and_off_is_the_default() {
        use govrun_provider::Effort;
        assert_eq!(parse("/effort"), Ok(Slash::Effort(None)));
        assert_eq!(
            parse("/effort high"),
            Ok(Slash::Effort(Some(Some(Effort::High))))
        );
        assert_eq!(
            parse("/effort max"),
            Ok(Slash::Effort(Some(Some(Effort::Max))))
        );
        assert_eq!(parse("/effort off"), Ok(Slash::Effort(Some(None))));
        assert_eq!(parse("/effort default"), Ok(Slash::Effort(Some(None))));
        assert!(
            parse("/effort loud")
                .unwrap_err()
                .contains("low, medium, high, max or off")
        );
        assert!(help_lines().iter().any(|l| l.starts_with("/effort")));
    }

    #[test]
    fn the_wired_commands_parse_and_every_command_has_help_and_a_palette_row() {
        assert_eq!(parse("/learn apply 1,3"), Ok(Slash::LearnApply(vec![1, 3])));
        assert_eq!(parse("/learn deep"), Ok(Slash::LearnDeep));
        assert!(parse("/learn apply x").is_err());
        assert_eq!(
            parse("/run review ship the login fix"),
            Ok(Slash::Run(Some((
                "review".into(),
                "ship the login fix".into()
            ))))
        );
        assert_eq!(parse("/run"), Ok(Slash::Run(None)));
        assert!(parse("/run review").is_err());
        assert_eq!(parse("/lessons"), Ok(Slash::Lessons));
        for c in ["/agents", "/context", "/precedent", "/notes"] {
            assert!(parse(c).is_ok(), "{c}");
        }
        let help = help_lines();
        let palette = crate::choices::palette("");
        for (c, _) in COMMANDS {
            assert!(
                help.iter().any(|l| l.split_whitespace().next() == Some(c)),
                "{c} in /help"
            );
            assert!(
                palette.rows.iter().any(|r| r.key == *c),
                "{c} in the palette"
            );
            assert!(parse(c).is_ok() || *c == "/run", "{c} parses");
        }
    }

    #[test]
    fn help_descriptions_share_one_column_and_the_mode_hint_uses_the_command_words() {
        let help = help_lines();
        let col = |l: &str| {
            let head = l.split_whitespace().next().unwrap();
            let head = if l.starts_with("/model [filter]") {
                "/model [filter]"
            } else {
                head
            };
            head.len() + l[head.len()..].len() - l[head.len()..].trim_start().len()
        };
        let body: Vec<&String> = help.iter().filter(|l| !l.starts_with("govrun ")).collect();
        let at = col(body[0]);
        for l in &body {
            assert_eq!(col(l), at, "{l:?} in {body:#?}");
        }
        assert!(
            help.iter()
                .any(|l| l.starts_with("/precedent") && col(l) == at)
        );
        let (_, mode) = CTA.iter().find(|(c, _)| *c == "/mode").unwrap();
        assert!(mode.contains("observe · enforce"), "{mode}");
        assert!(!mode.contains("auto") && !mode.contains("manual"), "{mode}");
        assert!(
            mode_lines(false)
                .iter()
                .all(|l| !l.contains("auto") && !l.contains("manual"))
        );
    }

    #[test]
    fn decide_words_that_are_questions_fall_through_to_the_usage_line() {
        for q in [
            "/decide model choice?",
            "/decide delegate the build?",
            "/decide test the build?",
        ] {
            assert_eq!(
                parse(q),
                Ok(Slash::Decide(Err(DECIDE_USAGE.to_string()))),
                "{q}"
            );
        }
        assert!(matches!(
            parse("/decide off | yes/no"),
            Ok(Slash::Decide(Ok(DecideArg { ref question, .. }))) if question == "off"
        ));
        assert_eq!(
            parse("/decide model"),
            Ok(Slash::Decision(DecisionArg::List))
        );
        assert_eq!(
            parse("/decide delegate low"),
            Ok(Slash::Decision(DecisionArg::Delegate(Some("low".into()))))
        );
        assert_eq!(
            parse("/decide delegate"),
            Ok(Slash::Decision(DecisionArg::Delegate(None)))
        );
        assert_eq!(
            parse("/decide review"),
            Ok(Slash::Decision(DecisionArg::Review(None)))
        );
        assert_eq!(
            parse("/decide review on"),
            Ok(Slash::Decision(DecisionArg::Review(Some("on".into()))))
        );
    }

    #[test]
    fn help_decide_names_review() {
        let (first, lines) = help_reply(Some("decide"), 100);
        assert!(!first);
        assert_eq!(lines[0], help_for("decide"));
        assert!(
            lines.iter().any(|l| l.contains("/decide review on|off")),
            "{lines:#?}"
        );
        assert!(
            ARGS.iter()
                .any(|(h, w)| *h == "/decide" && w.iter().any(|a| a.0 == "review"))
        );
    }

    #[test]
    fn slash_decide_parses_choice_yes_no_and_score() {
        use govrun_govern::decided::Form;
        let d = |line: &str| match parse(line) {
            Ok(Slash::Decide(r)) => r,
            other => panic!("{other:?}"),
        };
        let c = d("/decide which module owns this? | auth, billing, api @diff").unwrap();
        assert_eq!(c.question, "which module owns this?");
        assert_eq!(
            c.form,
            Form::Choice(vec!["auth".into(), "billing".into(), "api".into()])
        );
        assert_eq!(c.state, DecideState::Diff);
        let y = d("/decide safe to merge? | Yes / No").unwrap();
        assert_eq!((y.form, y.state), (Form::YesNo, DecideState::Transcript));
        let s = d("/decide how risky? | low, medium .. high @file src/a b.rs").unwrap();
        assert_eq!(
            s.form,
            Form::Score(vec!["low".into(), "medium".into(), "high".into()])
        );
        assert_eq!(s.state, DecideState::File("src/a b.rs".into()));
        assert_eq!(
            d("/decide q | a, b @last").unwrap().state,
            DecideState::Last
        );
        assert_eq!(
            d("/decide q | yes/no @paste").unwrap().state,
            DecideState::Paste
        );
        // An address in the options is not a state marker.
        let m = d("/decide who? | me@diff.io, you").unwrap();
        assert_eq!(m.state, DecideState::Transcript);
        // Wrong shapes say how to write it.
        assert_eq!(parse("/decide"), Ok(Slash::DecideCard));
        for bad in [
            "/decide no pipe",
            "/decide | a, b",
            "/decide q | only",
            "/decide q | a, a",
            "/decide q | yes/no @file",
            "/decide q | yes/no @diff extra",
            "/decide q | low .. ",
        ] {
            let e = d(bad).unwrap_err();
            assert!(e.contains(DECIDE_USAGE), "{bad}: {e}");
        }
    }

    #[test]
    fn permissions_prints_the_readable_form_and_accepts_both_spellings() {
        let want = Ok(Slash::Permissions(Some((
            "bash:ForcePush".into(),
            PermArg::Reset,
        ))));
        assert_eq!(parse("/permissions bash:ForcePush reset"), want);
        assert_eq!(parse("/permissions bash:forcepush reset"), want);
        assert_eq!(parse("/permissions git push --force reset"), want);
        assert_eq!(
            parse("/permissions git commit --amend allow"),
            Ok(Slash::Permissions(Some((
                "bash:Amend".into(),
                PermArg::Allow
            ))))
        );
        // A shape takes allow or reset; a shape that asks every time and
        // an unknown one are refused.
        assert!(parse("/permissions bash:ForcePush deny").is_err());
        let e = parse("/permissions bash:Discard allow").unwrap_err();
        assert!(e.contains("asks every time"), "{e}");
        assert!(parse("/permissions bash:Nope allow").is_err());
        assert!(parse("/permissions git push allow").is_err());
        assert_eq!(
            crate::perms::shape_lines(&{
                let s = govrun_govern::SessionPermissions::default();
                s.grant_shape(govrun_tools::ShapeClass::ForcePush);
                s
            })[0]
                .0,
            "· git push --force (this session) · allowed"
        );
    }

    #[test]
    fn permissions_parses_a_scoped_key_and_rejects_a_bad_scope() {
        assert_eq!(
            parse("/permissions bash:ForcePush@origin/main allow"),
            Ok(Slash::Permissions(Some((
                "bash:ForcePush@origin/main".into(),
                PermArg::Allow
            ))))
        );
        assert_eq!(
            parse("/permissions bash:delete@src/gen/ reset"),
            Ok(Slash::Permissions(Some((
                "bash:Delete@src/gen/".into(),
                PermArg::Reset
            ))))
        );
        assert!(parse("/permissions bash:ForcePush@origin/main deny").is_err());
        for (bad, want) in [
            (
                "/permissions bash:ForcePush@main allow",
                "not remote/branch",
            ),
            ("/permissions bash:Delete@../etc allow", "not a path inside"),
            ("/permissions bash:Delete@/etc allow", "not a path inside"),
            (
                "/permissions bash:Amend@main allow",
                "amend takes no target",
            ),
            ("/permissions bash:Discard@x allow", "asks every time"),
            ("/permissions bash:Nope@x allow", "unknown shape"),
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains(want), "{bad}: {e}");
        }
    }
}
