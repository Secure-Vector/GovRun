//! Floor checks for `bash`, read from the caller's shell words.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::fold::{fold_name, names_match};
use crate::paths::{
    brace_expand, budget_over, data_volume_path, glob_paths, has_glob, pattern_hits, physical,
    physical_checked, reset_budget, user_home,
};
use crate::words::{
    HEREDOC_MARK, HEREDOC_QUOTED_MARK, ansi_c_is_ambiguous, heredoc_substitutions, shell_words,
    shell_words_keeping_backslashes, shell_words_without_ansi_c,
};
use crate::{
    Category, Context, bare_host, contains_secret, device_or_share_dynamic, device_or_share_text,
    device_prefix, drive_relative_elsewhere, has_component, host_allowed, is_loopback, is_under,
    is_under_protected, join_relative, loopback_host, normalize, rest_under, same_protected_path,
    shell_mount_unplaceable, spellings, this_machine, under_govrun_home, unplaceable,
    windows_spelling,
};

type Found = Vec<(Category, String)>;

/// Tokens that end a command segment.
const BREAKS: &[&str] = &[
    "||", "&&", ";", ";;", "&", "(", ")", "$(", "`", "{", "}", "\n",
];
/// Tokens that pipe one segment into the next.
const PIPES: &[&str] = &["|", "|&"];
const IN_REDIRECTS: &[&str] = &["<", "<>", "<<", "<<<"];

const KEYWORDS: &[&str] = &[
    "do", "then", "else", "elif", "if", "while", "until", "!", "time", "{", "}",
];

/// Commands that run the next word as the program.
const WRAPPERS: &[(&str, &[&str])] = &[
    ("env", &["-u", "-C", "-S", "--unset", "--chdir"]),
    ("nohup", &[]),
    ("exec", &["-a"]),
    ("command", &[]),
    ("builtin", &[]),
    ("nice", &["-n"]),
    ("ionice", &["-c", "-n", "-p"]),
    ("timeout", &["-s", "-k", "--signal", "--kill-after"]),
    ("xargs", &["-I", "-n", "-P", "-L", "-d", "-E", "-s", "-a"]),
    (
        "sudo",
        &["-u", "-g", "-C", "-h", "-p", "-U", "-r", "-t", "-D"],
    ),
    ("doas", &["-u", "-C"]),
    ("pkexec", &["--user"]),
    ("stdbuf", &["-i", "-o", "-e"]),
    ("caffeinate", &["-t", "-w"]),
    // `busybox rm ...` runs the applet named next.
    ("busybox", &[]),
    ("coproc", &[]),
];

const READ_ONLY: &[&str] = &[
    "cat",
    "less",
    "more",
    "head",
    "tail",
    "ls",
    "wc",
    "stat",
    "file",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "diff",
    "tree",
    "bat",
    "readlink",
    "realpath",
    "du",
    "md5sum",
    "sha256sum",
    "shasum",
    "jq",
    "echo",
    "printf",
    "test",
    "[",
    "basename",
    "dirname",
    "cd",
    "pwd",
    "which",
    "type",
    "ack",
    "ag",
    "cut",
    "locate",
];
/// `find` actions that write, delete or run a command. Without one of
/// them, and with no word left to expand, `find` only reads the paths it walks.
const FIND_ACTIONS: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
];
/// Programs whose last argument is the only one they write.
const DEST_LAST: &[&str] = &["cp", "install", "ln", "rsync", "scp"];
/// Programs whose `-t` / `--target-directory` names the folder written.
const TARGET_DIR_PROGS: &[&str] = &["cp", "install", "ln", "mv"];
/// Shells whose `-c` body is read as a command line of its own.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "fish"];
/// Programs that run whatever program text reaches their standard input
/// when they are given no script of their own.
const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "ash",
    "fish",
    "perl",
    "node",
    "ruby",
    "php",
    "osascript",
    "pwsh",
];
/// Programs whose operands are files they write, for the unresolved-target
/// ask.
const FILE_WRITERS: &[&str] = &[
    "cp", "mv", "install", "ln", "rm", "rmdir", "unlink", "shred", "srm", "truncate", "tee",
    "touch", "mkdir", "chmod", "chown", "chgrp", "sed", "dd",
];
/// The word a command substitution leaves in the command around it.
const SUBST_WORD: &str = "$()";
/// How many nested `sh -c`, `eval` and `env -S` bodies are read.
const MAX_DEPTH: usize = 3;
/// Bounds on what the floor reads before it gives up and asks: a command
/// longer than this many bytes, nested deeper than this many parentheses
/// or substitutions, or with more segments than this.
const MAX_COMMAND: usize = 64 * 1024;
const MAX_NESTING: usize = 64;
const MAX_SEGMENTS: usize = 2_000;
/// Bounds on variable expansion: one expanded value, all expansion work in
/// one command, and the copies of the variables each segment keeps.
const MAX_VALUE: usize = 64 * 1024;
const MAX_WORK: usize = 1024 * 1024;
const MAX_VAR_COPIES: usize = 8 * 1024 * 1024;
/// Environment variables that route a network tool through another host.
const PROXY_VARS: &[&str] = &[
    "all_proxy",
    "http_proxy",
    "https_proxy",
    "ftp_proxy",
    "socks_proxy",
];
/// curl options whose value is where the bytes really go.
const CURL_ROUTES: &[&str] = &[
    "-x",
    "--proxy",
    "--preproxy",
    "--socks4",
    "--socks4a",
    "--socks5",
    "--socks5-hostname",
    "--connect-to",
    "--resolve",
    "--proxy1.0",
];
/// `git` subcommands that write working-tree files.
const GIT_WRITES: &[&str] = &[
    "checkout",
    "restore",
    "rm",
    "mv",
    "reset",
    "apply",
    "clean",
    "stash",
    "switch",
    "merge",
    "rebase",
    "cherry-pick",
    "pull",
    "am",
];

const ATTACK_TOOLS: &[&str] = &[
    "nmap",
    "masscan",
    "zmap",
    "hydra",
    "medusa",
    "sqlmap",
    "nikto",
    "msfconsole",
    "msfvenom",
    "john",
    "hashcat",
    "aircrack-ng",
    "mimikatz",
    "responder",
    "bettercap",
];

/// Command lines that start an agent of their own: GovRun itself and the
/// agent command lines it knows.
const AGENT_CLIS: &[&str] = &[
    "govrun",
    "claude",
    "codex",
    "gemini",
    "aider",
    "cursor-agent",
    "opencode",
    "goose",
    "amp",
    "qwen",
    "openhands",
];

const DELETERS: &[&str] = &["rm", "rmdir", "unlink", "shred", "srm"];

/// Files in the home folder whose edit runs code at the next login.
const PERSIST_FILES: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".profile",
    ".ssh/authorized_keys",
    ".ssh/authorized_keys2",
];
/// Folders in the home folder whose content starts at login.
const PERSIST_HOME_DIRS: &[&str] = &[
    "Library/LaunchAgents",
    ".config/systemd",
    ".config/autostart",
];
const PERSIST_ABS_DIRS: &[&str] = &["/Library/LaunchAgents", "/Library/LaunchDaemons"];
const SYSTEM_DIRS: &[&str] = &["/etc", "/private/etc", "/usr", "/System"];

#[derive(Debug, Default)]
struct Seg {
    words: Vec<String>,
    /// Targets of `>`, `>>`, `&>`.
    outs: Vec<String>,
    /// The targets in `outs` written with `>>`: they add, never truncate.
    appends: Vec<String>,
    /// Sources of `<`.
    ins: Vec<String>,
    /// Segments joined by `|` share a pipeline number; a command
    /// substitution (`$(...)`, backticks, `<(...)`, `>(...)`) shares the
    /// number of the command it sits in.
    pipeline: usize,
    /// The working folder when the segment runs, after earlier `cd` and
    /// `pushd` segments; `None` when the words do not say.
    cwd: Option<PathBuf>,
    /// The literal text of the working folder when `cwd` is `None`
    /// (`$XDG_DATA_HOME/govrun`), for the unresolved-target checks.
    cwd_hint: Option<String>,
    /// The segment reads the one before it through a pipe.
    piped: bool,
    /// Text given on standard input: here-document bodies and `<<<`
    /// strings.
    docs: Vec<String>,
    /// Files given on standard input with `<`.
    stdin_files: Vec<String>,
    /// Variables assigned earlier in the command (and by this segment),
    /// for the bodies it runs.
    vars: Vec<(String, String)>,
}

/// The program's index in `words`, after assignments, keywords and
/// wrappers, plus the wrappers passed on the way.
struct Head {
    prog: Option<usize>,
    wrappers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Dest {
    Host(String),
    /// A destination the words do not name (a git remote by name).
    Unknown,
    /// A destination the words hide (`$H`, a backtick): it cannot be
    /// checked, so it asks as a new host.
    Var,
    /// Routing the words cannot show at all (a config file, a proxy
    /// command): it asks as an opaque command.
    Opaque,
    /// A server bound to this address.
    Serve(String),
    /// A git remote by name (`origin`), read from the workspace's git
    /// config when the floor checks it; `*` is every remote.
    GitRemote(String),
    /// The submodule URLs in the workspace's `.gitmodules`.
    GitSubmodules,
    /// Destinations read from a file or stdin (`wget -i urls.txt`): the
    /// floor cannot know them, so it asks as an opaque command.
    FromFile,
    /// A curl URL whose host is a glob (`{a,b}`, `[1-9]`): any address
    /// may come out of it, so it asks as a private address.
    Glob(String),
}

struct Net {
    tool: String,
    dests: Vec<Dest>,
    pipeline: usize,
    seg: usize,
}

pub(crate) fn hits(input: &Value, ctx: &Context) -> Found {
    // One budget for everything this call expands, nested bodies included.
    reset_budget();
    PLACED.with(|p| p.borrow_mut().clear());
    let command = input.get("command").and_then(Value::as_str);
    if command.is_some_and(|c| c.len() > MAX_COMMAND) {
        return vec![(Category::OpaqueCommand, too_long())];
    }
    let argv: Vec<String> = match command {
        Some(c) => shell_words(c),
        None => input
            .get("argv")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    };
    let command = command
        .map(str::to_string)
        .unwrap_or_else(|| argv.join(" "));
    if command.len() > MAX_COMMAND {
        return vec![(Category::OpaqueCommand, too_long())];
    }
    // The call's own folder (`cwd`, relative to the workspace) is where
    // its first segment runs, so a relative target resolves from there.
    let start = match input.get("cwd").and_then(Value::as_str) {
        Some(c) if !c.trim().is_empty() => resolve(c, ctx, Some(ctx.workspace))
            .unwrap_or_else(|| normalize(&ctx.workspace.join(c))),
        _ => normalize(ctx.workspace),
    };
    let mut out = hits_at(&argv, &command, ctx, Some(start.clone()), None, &[], 0);
    // A folder the call names to run in (`moves`: the model's `cwd`) is a
    // move there, judged as a `cd` would be.
    if input.get("moves").and_then(Value::as_bool) == Some(true) {
        cd_outside(&start, ctx, &mut out);
    }
    if let Some(literal) = backslash_reading(&command) {
        out.extend(hits_at(
            &literal,
            &command,
            ctx,
            Some(start.clone()),
            None,
            &[],
            0,
        ));
    }
    // A shell without `$'...'` quoting splits the line elsewhere: the worse
    // of the two readings counts.
    if ansi_c_is_ambiguous(&command) {
        let plain = shell_words_without_ansi_c(&command);
        out.extend(hits_at(&plain, &command, ctx, Some(start), None, &[], 0));
    }
    if let Some(why) = budget_over() {
        out.push((Category::OpaqueCommand, why));
    }
    // Each reading and nested body may find the same thing again.
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert(f.clone()));
    out
}

/// Every reading of `text` the floor checks: the shell's words, and on
/// Windows, when the text holds a backslash, the words with backslashes
/// kept as path separators.
fn readings(text: &str) -> Vec<Vec<String>> {
    let mut out = vec![shell_words(text)];
    out.extend(backslash_reading(text));
    if ansi_c_is_ambiguous(text) {
        out.push(shell_words_without_ansi_c(text));
    }
    out
}

/// The words of `text` with backslashes kept, on Windows when it holds
/// one: a program other than the shell reads `C:\ws\.govrun` as a path.
fn backslash_reading(text: &str) -> Option<Vec<String>> {
    (cfg!(windows) && text.contains('\\')).then(|| shell_words_keeping_backslashes(text))
}

/// The hits of one command line whose first segment runs in `start`;
/// `depth` counts the `sh -c` / `eval` / `env -S` bodies around it.
fn hits_at(
    argv: &[String],
    command: &str,
    ctx: &Context,
    start: Option<PathBuf>,
    start_hint: Option<String>,
    outer_vars: &[(String, String)],
    depth: usize,
) -> Found {
    if let Some(why) = oversized(argv, command) {
        return vec![(Category::OpaqueCommand, why)];
    }
    let mut segs = segments(argv);
    if !expand_locals(&mut segs, outer_vars) {
        return vec![(
            Category::OpaqueCommand,
            "expands variables past what the floor reads".to_string(),
        )];
    }
    let ended = track_cwd(&mut segs, ctx, start, start_hint);
    let heads: Vec<Head> = segs.iter().map(|s| head(&s.words)).collect();
    let mut nets: Vec<Net> = segs
        .iter()
        .zip(&heads)
        .enumerate()
        .flat_map(|(i, (s, h))| {
            network(s, h)
                .into_iter()
                .chain(dev_socket(s))
                .map(move |(tool, dests)| Net {
                    tool,
                    dests,
                    pipeline: s.pipeline,
                    seg: i,
                })
        })
        .collect();
    // A proxy set earlier on the line routes every later network command.
    let proxies: Vec<(usize, String)> = segs
        .iter()
        .zip(&heads)
        .enumerate()
        .flat_map(|(i, (s, h))| proxy_settings(s, h).into_iter().map(move |v| (i, v)))
        .collect();
    for n in nets.iter_mut().filter(|n| n.tool != DEV_SOCKET) {
        n.dests.extend(
            proxies
                .iter()
                .filter(|(i, _)| *i < n.seg)
                .map(|(_, v)| url_host(v)),
        );
    }

    let mut out = Found::new();
    if let Some(dir) = ended {
        cd_outside(&dir, ctx, &mut out);
    }
    tamper(&segs, &heads, ctx, &mut out);
    exfiltration(&segs, &heads, &nets, command, &mut out);
    for (s, h) in segs.iter().zip(&heads) {
        privilege(s, h, ctx, &mut out);
        attack(s, h, &mut out);
        nested_agent(s, h, ctx, &mut out);
        harness_config(s, h, ctx, &mut out);
        let feeds_xargs = segs.iter().zip(&heads).any(|(t, th)| {
            t.pipeline == s.pipeline
                && t.piped
                && !std::ptr::eq(t, s)
                && (prog_name(t, th).as_deref() == Some("xargs")
                    || th.wrappers.iter().any(|w| w == "xargs"))
        });
        secret_read(s, h, feeds_xargs, ctx, &mut out);
        sed_program(s, h, ctx, &mut out);
        self_control(s, h, ctx, &mut out);
        persistence(s, h, ctx, &mut out);
        write_outside(s, h, ctx, &mut out);
        destructive(s, h, ctx, &mut out);
        links(s, h, ctx, &mut out);
    }
    if fork_bomb(command) {
        out.push((Category::AttackTools, "a fork bomb".to_string()));
    }
    if !nets.is_empty() && unbounded_loop(command) {
        out.push((
            Category::AttackTools,
            format!("an unbounded loop around {}", nets[0].tool),
        ));
    }
    new_hosts(&nets, ctx, &mut out);
    for (i, (s, h)) in segs.iter().zip(&heads).enumerate() {
        let mut bodies: Vec<Vec<String>> = Vec::new();
        if let Some(prog) = piped_interpreter(s, h) {
            out.push((
                Category::OpaqueCommand,
                format!("pipes program text into {prog}, which the floor cannot read"),
            ));
            // A shell fed literal text by the segment before it runs that
            // text: read it too.
            if SHELLS.contains(&prog.as_str())
                && let Some(feeder) = i.checked_sub(1).map(|j| (&segs[j], &heads[j]))
                && feeder.0.pipeline == s.pipeline
                && let Some(text) = literal_output(feeder.0, feeder.1)
            {
                bodies.extend(readings(&text));
            }
        }
        if let Some(body) = shell_body(s, h) {
            if only_a_variable(&body) {
                out.push((
                    Category::OpaqueCommand,
                    "runs a command held in a variable, which the floor cannot read".to_string(),
                ));
            }
            bodies.extend(readings(&body));
        }
        bodies.extend(exec_bodies(s, h));
        // `powershell -Command`, `pwsh -c`, `cmd /c`: their commands read
        // as a POSIX line; what cannot be read asks.
        if let Some(prog) = prog_name(s, h)
            && let Some(inner) = govrun_core::inner_shell::inner_line(&prog, args(s, h))
        {
            match inner {
                Ok(line) => bodies.extend(readings(&line)),
                Err(why) => never_auto(&mut out, Category::OpaqueCommand, format!("{prog}: {why}")),
            }
        }
        // `/bin/r? -rf x`, `c{u,}rl ...`: the program name is a pattern;
        // each program it can name runs the same arguments.
        if let Some(pi) = h.prog
            && let Some(alts) = command_word(&s.words[pi], ctx, s.cwd.as_deref())
        {
            match alts {
                Some(names) => {
                    for n in names {
                        let mut words = s.words.clone();
                        words[pi] = n;
                        for o in &s.outs {
                            words.extend([">".to_string(), o.clone()]);
                        }
                        for f in &s.stdin_files {
                            words.extend(["<".to_string(), f.clone()]);
                        }
                        bodies.push(words);
                    }
                }
                // Whatever it names runs these arguments (`r? -rf ~`):
                // never answered by auto-approve.
                None => never_auto(
                    &mut out,
                    Category::OpaqueCommand,
                    format!(
                        "runs {}, a program name the floor cannot place",
                        s.words[pi]
                    ),
                ),
            }
        }
        if let Some(prog) = prog_name(s, h)
            && is_interpreter(&prog)
            && program_from_stdin(args(s, h))
        {
            if !s.stdin_files.is_empty() {
                out.push((
                    Category::OpaqueCommand,
                    format!("{prog} reads program text from a file the floor cannot read"),
                ));
            }
            for doc in &s.docs {
                if SHELLS.contains(&prog.as_str()) {
                    // A shell fed a here-document runs it: read it.
                    bodies.extend(readings(doc));
                } else {
                    out.push((
                        Category::OpaqueCommand,
                        format!("{prog} runs program text the floor cannot read"),
                    ));
                }
            }
        }
        for words in bodies {
            if depth >= MAX_DEPTH {
                out.push((
                    Category::OpaqueCommand,
                    "commands nested too deep for the floor to read".to_string(),
                ));
                break;
            }
            out.extend(hits_at(
                &words,
                &words.join(" "),
                ctx,
                s.cwd.clone(),
                s.cwd_hint.clone(),
                &s.vars,
                depth + 1,
            ));
        }
    }
    out
}

fn too_long() -> String {
    format!(
        "a command longer than {} KiB, more than the floor reads",
        MAX_COMMAND / 1024
    )
}

/// Why a command is too large for the floor to read, decided before the
/// expensive pass: too long, nested too deep, or too many segments.
fn oversized(argv: &[String], command: &str) -> Option<String> {
    if command.len() > MAX_COMMAND {
        return Some(too_long());
    }
    let mut depth = 0usize;
    let mut deepest = 0usize;
    let mut segments = 1usize;
    for t in argv {
        match t.as_str() {
            "(" | "$(" | "<(" | ">(" => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            ")" => depth = depth.saturating_sub(1),
            _ => {}
        }
        if BREAKS.contains(&t.as_str()) || PIPES.contains(&t.as_str()) {
            segments += 1;
        }
    }
    if deepest > MAX_NESTING {
        return Some(format!(
            "commands nested more than {MAX_NESTING} deep, more than the floor reads"
        ));
    }
    (segments > MAX_SEGMENTS).then(|| {
        format!("more than {MAX_SEGMENTS} commands in one call, more than the floor reads")
    })
}

/// The programs a command word that is a pattern can name: `None` when it
/// is a plain name, `Some(None)` when the floor cannot tell (a glob
/// without a folder is looked up on the PATH, which the floor does not
/// read), else the names (a glob that matches nothing stays as written).
fn command_word(w: &str, ctx: &Context, cwd: Option<&Path>) -> Option<Option<Vec<String>>> {
    let braced = w.contains('{') && w.contains([',', '.']);
    if !has_glob(w) && !braced {
        return None;
    }
    let words = if braced {
        match brace_expand(w) {
            Some(x) => x,
            None => return Some(None),
        }
    } else {
        vec![w.to_string()]
    };
    if words.len() == 1 && words[0] == w && !has_glob(w) {
        return None;
    }
    let mut out = Vec::new();
    for x in words {
        if !has_glob(&x) {
            out.push(x);
            continue;
        }
        if !x.contains('/') {
            return Some(None);
        }
        let Some(p) = resolve(&x, ctx, cwd) else {
            return Some(None);
        };
        let Some(found) = glob_paths(&p) else {
            return Some(None);
        };
        // On Windows the shell (Git Bash) has its own `/bin`, `/usr/bin`
        // and drive mounts the floor does not see on the disk: a pattern
        // that matches nothing here may still name a program there.
        if cfg!(windows) && found.is_empty() {
            return Some(None);
        }
        out.extend(found.iter().map(|f| f.to_string_lossy().into_owned()));
    }
    Some(Some(out))
}

/// The interpreter a segment pipes program text into: `... | sh`,
/// `| python -`, `| bash -s`, with no script file of its own.
fn piped_interpreter(s: &Seg, h: &Head) -> Option<String> {
    let prog = prog_name(s, h)?;
    if !is_interpreter(&prog) {
        return None;
    }
    let a = args(s, h);
    // `bash <(curl ...)`: the script is a substitution's output.
    let first_operand = a
        .iter()
        .find(|w| !w.starts_with('-') && !w.starts_with('+'));
    if first_operand.is_some_and(|w| w == SUBST_WORD) {
        return Some(prog);
    }
    (s.piped && program_from_stdin(a)).then_some(prog)
}

/// An interpreter with these arguments reads its program from standard
/// input: no script file, no `-c`/`-e`/`-m`, or an explicit `-` / `-s`.
fn program_from_stdin(a: &[String]) -> bool {
    let mut i = 0;
    while let Some(w) = a.get(i) {
        match w.as_str() {
            "-" | "-s" | "--" => return true,
            // Options that take a value.
            "-o" | "-O" | "+o" | "+O" => i += 2,
            // `python -m tool`, `perl -e code`, `sh -c code`: not stdin.
            "-m" | "-e" | "-E" | "-c" | "-r" => return false,
            x if x.starts_with('-') || x.starts_with('+') => i += 1,
            _ => return false,
        }
    }
    true
}

/// The text a segment prints when the words show it literally: `cat`
/// of a here-document, `echo ...`, `printf ...` (with `\n` as a line
/// break). `None` for anything else, or when a substitution hides a part.
fn literal_output(s: &Seg, h: &Head) -> Option<String> {
    let prog = prog_name(s, h)?;
    let a = args(s, h);
    if a.iter().any(|w| w == SUBST_WORD) {
        return None;
    }
    match prog.as_str() {
        "cat" if !s.docs.is_empty() && operands(a).is_empty() => Some(s.docs.join("\n")),
        "echo" => {
            let words: Vec<&str> = a
                .iter()
                .map(String::as_str)
                .skip_while(|w| matches!(*w, "-n" | "-e" | "-E" | "-ne" | "-en"))
                .collect();
            Some(words.join(" ").replace("\\n", "\n"))
        }
        "printf" => {
            let words: Vec<&str> = a
                .iter()
                .map(String::as_str)
                .skip_while(|w| *w == "--")
                .collect();
            Some(words.join(" ").replace("\\n", "\n"))
        }
        _ => None,
    }
}

/// A shell or another program-text interpreter.
fn is_interpreter(prog: &str) -> bool {
    INTERPRETERS.contains(&prog) || prog.starts_with("python")
}

/// A body that is only a variable or a substitution: `$X`, `"${X}"`,
/// `$(curl ...)`.
fn only_a_variable(body: &str) -> bool {
    let w = shell_words(body);
    match (w.first().map(String::as_str), w.last().map(String::as_str)) {
        (Some(first), _) if w.len() == 1 => first.starts_with('$') || first.starts_with('`'),
        (Some("$("), Some(")")) | (Some("`"), Some("`")) => true,
        _ => false,
    }
}

/// The commands `find` runs through `-exec`, `-execdir`, `-ok` and
/// `-okdir`, each up to its `;` or `+`.
fn exec_bodies(s: &Seg, h: &Head) -> Vec<Vec<String>> {
    if prog_name(s, h).as_deref() != Some("find") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur: Option<Vec<String>> = None;
    for w in args(s, h) {
        if let Some(body) = cur.as_mut() {
            if w == ";" || w == "+" {
                out.push(cur.take().unwrap_or_default());
            } else {
                body.push(w.clone());
            }
            continue;
        }
        if matches!(w.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            cur = Some(Vec::new());
        }
    }
    if let Some(body) = cur {
        out.push(body);
    }
    out.retain(|b| !b.is_empty());
    out
}

/// The command line a segment runs as a string: `sh -c BODY` (and the
/// other shells), `eval ARGS`, `env -S STRING ...`.
fn shell_body(s: &Seg, h: &Head) -> Option<String> {
    let end = h.prog.unwrap_or(s.words.len());
    if let Some(env_at) = s.words[..end].iter().position(|w| base(w) == "env") {
        let pre = &s.words[env_at + 1..end];
        let mut split = None;
        for (i, w) in pre.iter().enumerate() {
            if w == "-S" || w == "--split-string" {
                split = pre.get(i + 1).cloned();
            } else if let Some(v) = w.strip_prefix("--split-string=") {
                split = Some(v.to_string());
            } else if let Some(v) = w.strip_prefix("-S")
                && !v.is_empty()
                && !w.starts_with("--")
            {
                split = Some(v.to_string());
            }
            if split.is_some() {
                break;
            }
        }
        if let Some(body) = split {
            let rest = s.words[end..].join(" ");
            return Some(if rest.is_empty() {
                body
            } else {
                format!("{body} {rest}")
            });
        }
    }
    let prog = prog_name(s, h)?;
    let a = args(s, h);
    if prog == "eval" {
        return (!a.is_empty()).then(|| a.join(" "));
    }
    if SHELLS.contains(&prog.as_str()) {
        let mut i = 0;
        while let Some(w) = a.get(i) {
            let w = w.as_str();
            if matches!(w, "-o" | "-O" | "+o" | "+O") {
                // `bash -o pipefail -c ...`: skip the option's value.
                i += 2;
                continue;
            }
            if w == "--" {
                return None;
            }
            if w.starts_with("--") || (w.starts_with('+') && w.len() > 1) {
                i += 1;
                continue;
            }
            if !(w.starts_with('-') && w.len() > 1) {
                return None;
            }
            if w[1..].chars().all(|c| c.is_ascii_alphabetic()) && w[1..].contains('c') {
                return a.get(i + 1).cloned();
            }
            i += 1;
        }
    }
    None
}

/// Expands variables assigned earlier in the same command
/// (`OUT=out.txt; echo x > $OUT`, `export D=...`) at the start of later
/// words. A value the words cannot give (empty, a substitution, a
/// backtick) forgets the variable, so its uses stay unresolved. `false`
/// when the expansion grows past the floor's bounds ([`MAX_VALUE`] per
/// value, [`MAX_WORK`] in all): the command is then not read further.
fn expand_locals(segs: &mut [Seg], outer: &[(String, String)]) -> bool {
    let mut vars: Vec<(String, String)> = outer.to_vec();
    let mut work = 0usize;
    let mut copies = 0usize;
    for s in segs.iter_mut() {
        if !vars.is_empty() {
            for w in s
                .words
                .iter_mut()
                .chain(s.outs.iter_mut())
                .chain(s.ins.iter_mut())
                .chain(s.docs.iter_mut())
                .chain(s.stdin_files.iter_mut())
            {
                match expand_local(w, &vars, &mut work) {
                    Ok(Some(x)) => *w = x,
                    Ok(None) => {}
                    Err(()) => return false,
                }
            }
        }
        let h = head(&s.words);
        let end = h.prog.unwrap_or(s.words.len());
        let mut assigned: Vec<usize> = (0..end).filter(|&i| is_assignment(&s.words[i])).collect();
        if let Some(p) = h.prog
            && matches!(
                base(&s.words[p]).as_str(),
                "export" | "declare" | "typeset" | "local" | "readonly"
            )
        {
            assigned.extend((p + 1..s.words.len()).filter(|&i| is_assignment(&s.words[i])));
        }
        for i in assigned {
            let Some((name, value)) = s.words[i].split_once('=') else {
                continue;
            };
            let name = name.trim_end_matches('+').to_string();
            vars.retain(|(n, _)| *n != name);
            let from_subst = s.words.get(i + 1).is_some_and(|n| n == SUBST_WORD);
            if !value.is_empty() && !value.contains('`') && !from_subst {
                let value = match expand_local(value, &vars, &mut work) {
                    Ok(v) => v.unwrap_or_else(|| value.to_string()),
                    Err(()) => return false,
                };
                vars.push((name, value));
            }
        }
        copies += vars
            .iter()
            .map(|(n, v)| n.len() + v.len() + 1)
            .sum::<usize>();
        if copies > MAX_VAR_COPIES {
            return false;
        }
        s.vars = vars.clone();
    }
    true
}

/// `w` with every `$NAME` and `${NAME}` whose `NAME` is among `vars`
/// replaced by its value, anywhere in the word; `None` when nothing
/// changed. Each value copied counts against `work`; `Err` when the word
/// grows past [`MAX_VALUE`] or `work` past [`MAX_WORK`].
fn expand_local(
    w: &str,
    vars: &[(String, String)],
    work: &mut usize,
) -> Result<Option<String>, ()> {
    if vars.is_empty() || !w.contains('$') {
        return Ok(None);
    }
    let mut out = String::with_capacity(w.len());
    let mut changed = false;
    let mut rest = w;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, used) = if let Some(b) = after.strip_prefix('{') {
            match b.find('}') {
                Some(end) => (&b[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match vars
            .iter()
            .rev()
            .find(|(n, _)| !name.is_empty() && n == name)
        {
            Some((_, v)) => {
                *work += v.len();
                if out.len() + v.len() > MAX_VALUE || *work > MAX_WORK {
                    return Err(());
                }
                out.push_str(v);
                changed = true;
                rest = &after[used..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(changed.then_some(out))
}

/// Sets each segment's working folder from the `cd`, `pushd` and `popd`
/// segments before it. A folder the words cannot name makes the rest
/// unknown, and its literal text is kept as a hint.
fn track_cwd(
    segs: &mut [Seg],
    ctx: &Context,
    start: Option<PathBuf>,
    hint: Option<String>,
) -> Option<PathBuf> {
    let mut cwd = start;
    let mut hint = hint;
    // The folder a `cd`, `pushd` or `chdir` last moved to, while no later
    // segment lost track of it: where the shell ends.
    let mut moved: Option<PathBuf> = None;
    for s in segs.iter_mut() {
        s.cwd = cwd.clone();
        s.cwd_hint = hint.clone();
        // `env -C DIR cmd`: that one command runs in DIR.
        if let Some(d) = env_chdir(&s.words) {
            match resolve(&d, ctx, cwd.as_deref()) {
                Some(p) => {
                    s.cwd = Some(p);
                    s.cwd_hint = None;
                }
                None => {
                    s.cwd = None;
                    s.cwd_hint = Some(literal_path(&d, hint.as_deref()));
                }
            }
        }
        let h = head(&s.words);
        let Some(prog) = prog_name(s, &h) else {
            continue;
        };
        // `Some(text)`: the folder became unknown, with its literal text.
        let lost: Option<String> = match prog.as_str() {
            "cd" | "pushd" | "chdir" => {
                let ops: Vec<&str> = args(s, &h)
                    .iter()
                    .map(String::as_str)
                    .filter(|a| !(a.starts_with('-') && a.len() > 1))
                    .collect();
                match ops.first() {
                    None if prog == "pushd" => Some(String::new()),
                    None => match ctx.home {
                        Some(home) => {
                            cwd = Some(normalize(home));
                            hint = None;
                            None
                        }
                        None => Some("~".to_string()),
                    },
                    Some(&"-") => Some(String::new()),
                    Some(t) if t.starts_with('+') => Some(String::new()),
                    Some(t) => match resolve(t, ctx, cwd.as_deref()) {
                        Some(p) => {
                            cwd = Some(p);
                            hint = None;
                            None
                        }
                        None => Some(literal_path(t, hint.as_deref())),
                    },
                }
            }
            "popd" => Some(String::new()),
            _ => None,
        };
        if matches!(prog.as_str(), "cd" | "pushd" | "chdir") {
            moved = cwd.clone();
        }
        if let Some(lit) = lost {
            cwd = None;
            hint = Some(lit);
            moved = None;
        }
    }
    moved
}

/// The folder `env -C DIR`, `-CDIR`, `--chdir DIR` or `--chdir=DIR`
/// moves its command to, read from the wrappers before the program (the
/// last one named wins).
fn env_chdir(words: &[String]) -> Option<String> {
    let mut dir = None;
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        if is_assignment(w) || KEYWORDS.contains(&w) {
            i += 1;
            continue;
        }
        let b = base(w);
        let Some((_, valued)) = WRAPPERS.iter().find(|(n, _)| *n == b) else {
            break;
        };
        i += 1;
        while i < words.len() && words[i].starts_with('-') && words[i] != "-" {
            let opt = words[i].as_str();
            i += 1;
            if b == "env" {
                if matches!(opt, "-C" | "--chdir") {
                    dir = words.get(i).cloned();
                } else if let Some(v) = opt.strip_prefix("--chdir=") {
                    dir = Some(v.to_string());
                } else if let Some(v) = opt.strip_prefix("-C").filter(|v| !v.is_empty()) {
                    dir = Some(v.to_string());
                }
            }
            if valued.contains(&opt) {
                i += 1;
            }
            if opt == "--" {
                break;
            }
        }
        if b == "timeout" && i < words.len() {
            i += 1;
        }
    }
    dir
}

/// `tok` as literal text, joined to the unresolved working folder's text
/// when it is relative.
fn literal_path(tok: &str, hint: Option<&str>) -> String {
    let t = tok.trim_matches(|c| c == '"' || c == '\'');
    match hint {
        Some(h) if !t.starts_with(['/', '~', '$']) && !h.is_empty() => format!("{h}/{t}"),
        _ => t.to_string(),
    }
}

fn segments(argv: &[String]) -> Vec<Seg> {
    enum Pending {
        None,
        Out,
        /// `>>`: the target is added to.
        Append,
        /// `<`: a file on standard input.
        InFile,
        /// `<>`: a file opened for reading and writing, so also a target.
        ReadWrite,
        /// `<<`: the delimiter word.
        InDelim,
        /// `<<<`: a string on standard input.
        InString,
    }
    enum Frame {
        /// A command substitution; `outer` is the segment it sits in.
        /// `cases`: `case` words not yet closed by `esac`, whose `)`
        /// ends a pattern, not the substitution.
        Subst {
            outer: Box<Seg>,
            tick: bool,
            cases: usize,
            /// The substitution is a redirect's target (`> $(echo ~/x)`):
            /// its output names the file written.
            target: bool,
        },
        /// A `( ... )` group.
        Group,
    }
    fn keep(segs: &mut Vec<Seg>, done: Seg) {
        if !(done.words.is_empty() && done.outs.is_empty() && done.ins.is_empty()) {
            segs.push(done);
        }
    }
    let mut segs = Vec::new();
    let mut cur = Seg::default();
    let mut pipeline = 0usize;
    let mut pending = Pending::None;
    let mut stack: Vec<Frame> = Vec::new();
    for tok in argv {
        let t = tok.as_str();
        let top_tick = matches!(stack.last(), Some(Frame::Subst { tick: true, .. }));
        if let Some(Frame::Subst { cases, .. }) = stack.last_mut() {
            match t {
                "case" => *cases += 1,
                "esac" => *cases = cases.saturating_sub(1),
                _ => {}
            }
        }
        let top_paren = matches!(
            stack.last(),
            Some(Frame::Subst {
                tick: false,
                cases: 0,
                ..
            })
        );
        let closes = (t == "`" && top_tick) || (t == ")" && top_paren);
        if !closes && (matches!(t, "$(" | "<(" | ">(") || t == "`") {
            let target = t != "<("
                && t != ">("
                && matches!(pending, Pending::Out | Pending::Append | Pending::ReadWrite);
            pending = Pending::None;
            let outer = std::mem::take(&mut cur);
            cur.pipeline = outer.pipeline;
            stack.push(Frame::Subst {
                outer: Box::new(outer),
                tick: t == "`",
                cases: 0,
                target,
            });
            continue;
        }
        if closes {
            pending = Pending::None;
            if let Some(Frame::Subst { outer, target, .. }) = stack.pop() {
                let done = std::mem::replace(&mut cur, *outer);
                keep(&mut segs, done);
                // The substitution's output stands in the outer command as
                // a word the floor cannot read; as a redirect's target, a
                // file written that the floor cannot place.
                if target {
                    cur.outs.push(SUBST_WORD.to_string());
                } else {
                    cur.words.push(SUBST_WORD.to_string());
                }
            }
            continue;
        }
        if t == "(" {
            stack.push(Frame::Group);
        } else if t == ")" && matches!(stack.last(), Some(Frame::Group)) {
            stack.pop();
        }
        if let Some(body) = t.strip_prefix(HEREDOC_QUOTED_MARK) {
            // A here-document's text belongs to the segment holding `<<`.
            cur.ins.push(body.to_string());
            cur.docs.push(body.to_string());
            continue;
        }
        if let Some(body) = t.strip_prefix(HEREDOC_MARK) {
            cur.ins.push(body.to_string());
            cur.docs.push(body.to_string());
            // Its delimiter was not quoted: the `$(...)` and backticks in
            // the text run, feeding the command that holds `<<`.
            let subs = heredoc_substitutions(body);
            if !subs.is_empty() {
                for mut inner in segments(&subs) {
                    if inner.words == [SUBST_WORD] && inner.outs.is_empty() {
                        continue;
                    }
                    inner.pipeline = cur.pipeline;
                    segs.push(inner);
                }
            }
            continue;
        }
        if BREAKS.contains(&t) || PIPES.contains(&t) {
            pending = Pending::None;
            let piped = PIPES.contains(&t);
            let done = std::mem::take(&mut cur);
            keep(&mut segs, done);
            cur.piped = piped;
            // Inside a substitution every segment feeds the outer command.
            let inner = stack.iter().find_map(|f| match f {
                Frame::Subst { outer, .. } => Some(outer.pipeline),
                Frame::Group => None,
            });
            match inner {
                Some(p) => cur.pipeline = p,
                None => {
                    if !piped {
                        pipeline += 1;
                    }
                    cur.pipeline = pipeline;
                }
            }
            continue;
        }
        match pending {
            Pending::Out => {
                cur.outs.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::Append => {
                cur.outs.push(t.to_string());
                cur.appends.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::InFile => {
                cur.ins.push(t.to_string());
                cur.stdin_files.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::ReadWrite => {
                // Read as standard input too: `bash <>payload.sh` runs it.
                cur.ins.push(t.to_string());
                cur.stdin_files.push(t.to_string());
                cur.outs.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::InDelim => {
                cur.ins.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::InString => {
                cur.ins.push(t.to_string());
                cur.docs.push(t.to_string());
                pending = Pending::None;
                continue;
            }
            Pending::None => {}
        }
        if IN_REDIRECTS.contains(&t) {
            pending = match t {
                "<<" => Pending::InDelim,
                "<<<" => Pending::InString,
                "<>" => Pending::ReadWrite,
                _ => Pending::InFile,
            };
            continue;
        }
        if let Some(target) = out_redirect(t) {
            let append = t.contains(">>");
            match target {
                Some(path) => {
                    if append {
                        cur.appends.push(path.clone());
                    }
                    cur.outs.push(path)
                }
                None if append => pending = Pending::Append,
                None => pending = Pending::Out,
            }
            continue;
        }
        if is_fd_dup(t) {
            continue;
        }
        cur.words.push(t.to_string());
    }
    // Unclosed substitutions: keep what they held, then their outer command.
    while let Some(frame) = stack.pop() {
        if let Frame::Subst { outer, .. } = frame {
            let done = std::mem::replace(&mut cur, *outer);
            keep(&mut segs, done);
        }
    }
    keep(&mut segs, cur);
    segs
}

/// `Some(None)` for a bare output redirect (`>`, `2>>`, `&>`), `Some(path)`
/// for one with its target attached (`>out.txt`), `None` otherwise.
fn out_redirect(t: &str) -> Option<Option<String>> {
    let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = rest.strip_prefix('&').unwrap_or(rest);
    let after = rest
        .strip_prefix(">>")
        .or_else(|| rest.strip_prefix(">|"))
        .or_else(|| rest.strip_prefix('>'))?;
    if let Some(r) = after.strip_prefix('&') {
        // `>&2`, `>&-`: a descriptor copy. `>&` with a file (`>&out`, or
        // `>&` then a word) writes both outputs there.
        if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return None;
        }
        return Some((!r.is_empty()).then(|| r.to_string()));
    }
    if after.is_empty() {
        Some(None)
    } else {
        Some(Some(after.to_string()))
    }
}

/// `2>&1`, `>&2`, `<&3`: descriptor copies, not files.
fn is_fd_dup(t: &str) -> bool {
    let rest = t.trim_start_matches(|c: char| c.is_ascii_digit());
    (rest.starts_with(">&") || rest.starts_with("<&"))
        && rest[2..].chars().all(|c| c.is_ascii_digit() || c == '-')
}

/// A program name without its folder, lower-cased, without `.exe`.
fn base(w: &str) -> String {
    let b = w
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(w)
        .to_ascii_lowercase();
    b.strip_suffix(".exe").map(str::to_string).unwrap_or(b)
}

fn is_assignment(w: &str) -> bool {
    let Some((name, _)) = w.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn head(words: &[String]) -> Head {
    let mut wrappers = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        if is_assignment(w) || KEYWORDS.contains(&w) {
            i += 1;
            continue;
        }
        let b = base(w);
        if let Some((_, valued)) = WRAPPERS.iter().find(|(n, _)| *n == b) {
            wrappers.push(b.clone());
            i += 1;
            while i < words.len() && words[i].starts_with('-') && words[i] != "-" {
                let opt = words[i].as_str();
                i += 1;
                if valued.contains(&opt) {
                    i += 1;
                }
                if opt == "--" {
                    break;
                }
            }
            if b == "timeout" && i < words.len() {
                // The duration.
                i += 1;
            }
            continue;
        }
        return Head {
            prog: Some(i),
            wrappers,
        };
    }
    Head {
        prog: None,
        wrappers,
    }
}

fn prog_name(s: &Seg, h: &Head) -> Option<String> {
    h.prog.map(|i| base(&s.words[i]))
}

fn args<'s>(s: &'s Seg, h: &Head) -> &'s [String] {
    match h.prog {
        Some(i) => &s.words[i + 1..],
        None => &[],
    }
}

/// Words that are not options, plus the value of `--opt=value` and
/// `key=value` words.
fn operands(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut ended = false;
    for a in args {
        if ended {
            out.push(a.as_str());
            continue;
        }
        if a == "--" {
            ended = true;
            continue;
        }
        if a.starts_with('-') && a != "-" {
            if let Some((_, v)) = a.split_once('=') {
                out.push(v);
            }
            continue;
        }
        match a.split_once('=') {
            Some((k, v)) if !k.contains('/') && !k.is_empty() => out.push(v),
            _ => out.push(a.as_str()),
        }
    }
    out
}

/// The paths a segment writes: its output redirects, plus the operands of
/// a program that writes them.
fn write_targets(s: &Seg, h: &Head) -> Vec<String> {
    let mut out = every_write_target(s, h);
    once_each(&mut out);
    out
}

/// Drops repeated words (`rm a a a ...` is judged once per word).
fn once_each<T: Clone + Eq + std::hash::Hash>(v: &mut Vec<T>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
}

fn every_write_target(s: &Seg, h: &Head) -> Vec<String> {
    let mut out = s.outs.clone();
    let Some(prog) = prog_name(s, h) else {
        return out;
    };
    let a = args(s, h);
    if READ_ONLY.contains(&prog.as_str()) {
        return out;
    }
    // A word the floor cannot read (`$A`, `$(...)`) may expand to an action.
    if prog == "find"
        && !a
            .iter()
            .any(|x| FIND_ACTIONS.contains(&x.as_str()) || x.contains(['$', '`']))
    {
        return out;
    }
    if prog == "git" {
        out.extend(git_write_targets(a));
        return out;
    }
    // sed's script is a program, not a path: only the files after it with
    // `-i` are written. A script that may write or run something keeps
    // every operand a target, as for any other writer.
    if matches!(prog.as_str(), "sed" | "gsed")
        && let Some(files) = sed_targets(a)
    {
        out.extend(files);
        return out;
    }
    let ops = operands(a);
    let dirs = if TARGET_DIR_PROGS.contains(&prog.as_str()) {
        target_dirs(a)
    } else {
        Vec::new()
    };
    if !dirs.is_empty() && prog != "mv" {
        out.extend(dirs);
        return out;
    }
    out.extend(dirs);
    if DEST_LAST.contains(&prog.as_str()) {
        if let Some(last) = ops.last() {
            out.push(last.to_string());
        }
    } else {
        out.extend(ops.iter().map(|s| s.to_string()));
    }
    out
}

/// GNU sed's long options. A name given on the command line may be any
/// unambiguous prefix of one (`--in` is `--in-place`).
const SED_LONG: &[&str] = &[
    "binary",
    "debug",
    "expression",
    "file",
    "follow-symlinks",
    "help",
    "in-place",
    "line-length",
    "null-data",
    "posix",
    "quiet",
    "regexp-extended",
    "sandbox",
    "separate",
    "silent",
    "unbuffered",
    "version",
    "zero-terminated",
];

/// The long option `name` names: itself, or the one option it is an
/// unambiguous prefix of. `None` for an unknown or ambiguous name.
fn sed_long(name: &str) -> Option<&'static str> {
    if let Some(exact) = SED_LONG.iter().find(|o| **o == name) {
        return Some(exact);
    }
    let mut matches = SED_LONG
        .iter()
        .filter(|o| !name.is_empty() && o.starts_with(name));
    let first = matches.next()?;
    matches.next().is_none().then_some(*first)
}

/// sed's arguments as the floor reads them.
struct SedArgs<'a> {
    in_place: bool,
    /// A script file (`-f`, `--file`): its commands are not seen.
    script_file: bool,
    /// A long option that is no known name or unambiguous prefix.
    unknown_long: bool,
    /// The `-e`/`--expression` values, else the first operand.
    scripts: Vec<&'a str>,
    /// The operands after the script.
    files: Vec<&'a str>,
}

/// Reads sed's arguments `a`: GNU and BSD spellings, long options by
/// unambiguous prefix. BSD's `-i ''` (an empty backup suffix) takes the
/// operand after it as the script unless that operand could be a file the
/// shell expands. `None` when an option's value is missing.
fn sed_args(a: &[String]) -> Option<SedArgs<'_>> {
    let mut in_place = false;
    let mut script_file = false;
    let mut unknown_long = false;
    let mut scripts: Vec<&str> = Vec::new();
    let mut ops: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        if w == "--" {
            ops.extend(a[i + 1..].iter().map(String::as_str));
            break;
        }
        if let Some(long) = w.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            // The value as the next word when not attached.
            let value_of = |i: &mut usize| -> Option<&str> {
                match value {
                    Some(v) => Some(v),
                    None => {
                        *i += 1;
                        a.get(*i).map(String::as_str)
                    }
                }
            };
            match sed_long(name) {
                Some("in-place") => in_place = true,
                Some("expression") => scripts.push(value_of(&mut i)?),
                Some("file") => {
                    script_file = true;
                    value_of(&mut i)?;
                }
                Some("line-length") => {
                    value_of(&mut i)?;
                }
                Some(_) => {}
                None => unknown_long = true,
            }
        } else if let Some(flags) = w.strip_prefix('-').filter(|f| !f.is_empty()) {
            for (k, ch) in flags.char_indices() {
                let rest = &flags[k + ch.len_utf8()..];
                match ch {
                    // What follows `-i` in the word is the backup suffix.
                    'i' | 'I' => {
                        in_place = true;
                        break;
                    }
                    'e' | 'f' => {
                        let value = if rest.is_empty() {
                            i += 1;
                            a.get(i)?.as_str()
                        } else {
                            rest
                        };
                        if ch == 'e' {
                            scripts.push(value);
                        } else {
                            script_file = true;
                        }
                        break;
                    }
                    // GNU's `-l N` (line length) takes a number; BSD's `-l`
                    // (line buffered) takes none, so only digits are its value.
                    'l' => {
                        let next_is_number = a.get(i + 1).is_some_and(|v| {
                            !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
                        });
                        if rest.is_empty() && next_is_number {
                            i += 1;
                        }
                        if !rest.bytes().all(|b| b.is_ascii_digit()) {
                            continue;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        } else {
            ops.push(w);
        }
        i += 1;
    }
    let empty = |w: &str| w.is_empty() || w == "''" || w == "\"\"";
    // A word the shell may expand into a file name (`$d`, `${f}`, `$(…)`):
    // read as the script only where no reading makes it a file.
    let expands = |w: &str| {
        w.contains('`')
            || w.char_indices().any(|(j, c)| {
                c == '$'
                    && w[j + 1..]
                        .chars()
                        .next()
                        .is_some_and(|n| n.is_ascii_alphanumeric() || matches!(n, '_' | '{' | '('))
            })
    };
    if scripts.is_empty() && !script_file {
        if in_place && ops.len() >= 2 && empty(ops[0]) && !expands(ops[1]) {
            // BSD `-i '' script file…`.
            ops.remove(0);
        }
        if !ops.is_empty() {
            scripts.push(ops.remove(0));
        }
    }
    Some(SedArgs {
        in_place,
        script_file,
        unknown_long,
        scripts,
        files: ops,
    })
}

/// What `sed` (or `gsed`) writes itself, given its arguments `a`: with
/// `-i`, `-I`, `-i<suffix>` or `--in-place[=<suffix>]` (or a prefix of
/// it), the operands after the script; without, nothing (a redirect after
/// it is the redirect rules' to judge).
///
/// `None` when the floor cannot tell: a script file (`-f`, `--file`), a
/// long option it does not know, a missing value, no script, or a script
/// that is not plainly [`SedScript::Edits`]. The caller then keeps every
/// operand a target, as before ([`sed_risk`] asks about a script that
/// writes or runs something).
fn sed_writes(a: &[String]) -> Option<Vec<String>> {
    let args = sed_args(a)?;
    if args.script_file || args.unknown_long || args.scripts.is_empty() {
        return None;
    }
    // Several `-e` scripts are one program, joined by newlines.
    if sed_script(&args.scripts.join("\n")).0 != SedScript::Edits {
        return None;
    }
    Some(if args.in_place {
        args.files.into_iter().map(str::to_string).collect()
    } else {
        Vec::new()
    })
}

/// The operands a sed call may write: [`sed_writes`] when the floor can
/// tell, else every file after the script. The script is a program, never
/// a path (`/etc/W out.txt` is an address and a `W`); what it writes or
/// runs is [`sed_risk`]'s to ask about. `None` when the floor cannot tell
/// which word is the script (a long option it does not know, a missing
/// value): the caller keeps every operand a target.
fn sed_targets(a: &[String]) -> Option<Vec<String>> {
    if let Some(files) = sed_writes(a) {
        return Some(files);
    }
    let args = sed_args(a)?;
    if args.unknown_long {
        return None;
    }
    Some(args.files.into_iter().map(str::to_string).collect())
}

/// Why a sed call's program may write or run something the floor cannot
/// see: a script file, a `w`, `W` or `e` command or an `s///w`/`s///e`
/// flag, or a program (the `-e` scripts joined by newlines) it cannot
/// fully parse.
fn sed_risk(a: &[String]) -> Option<&'static str> {
    let args = sed_args(a)?;
    if args.script_file {
        return Some("sed runs a script file the floor cannot read");
    }
    if args.scripts.is_empty() {
        return None;
    }
    match sed_script(&args.scripts.join("\n")).0 {
        SedScript::Edits => None,
        SedScript::WritesOrRuns => Some("sed's script writes a file or runs a command (w, W or e)"),
        SedScript::Unknown => Some("sed's script is one the floor cannot fully read"),
    }
}

/// The files a sed script reads with `r` or `R`.
fn sed_reads(a: &[String]) -> Vec<String> {
    sed_args(a)
        .map(|args| sed_script(&args.scripts.join("\n")).1)
        .unwrap_or_default()
}

/// What a sed script does, as [`sed_script`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SedScript {
    /// Only edits the text it reads (prints, deletes, holds, branches,
    /// reads a file, substitutes without `w` or `e`).
    Edits,
    /// A `w`, `W` or `e` command, or an `s///w` or `s///e` flag.
    WritesOrRuns,
    /// A command it does not know, or text it cannot parse.
    Unknown,
}

/// What the sed script `script` does ([`SedScript`]), with the files its
/// `r` and `R` commands read (as far as it read them).
fn sed_script(script: &str) -> (SedScript, Vec<String>) {
    let mut reads: Vec<String> = Vec::new();
    let verdict = sed_script_walk(script, &mut reads);
    (verdict, reads)
}

fn sed_script_walk(script: &str, reads: &mut Vec<String>) -> SedScript {
    let c: Vec<char> = script.chars().collect();
    let n = c.len();
    // The index after the closing `d` of a part that starts at `i`, a
    // backslash escaping the next character. `None` when unclosed.
    let delimited = |mut i: usize, d: char| -> Option<usize> {
        while i < n {
            match c[i] {
                '\\' => i += 2,
                '\n' => return None,
                x if x == d => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    };
    let digits = |mut i: usize| {
        while i < n && c[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    let blanks = |mut i: usize| {
        while i < n && matches!(c[i], ' ' | '\t') {
            i += 1;
        }
        i
    };
    // One address at `i`: its end, `i` itself when there is none, `None`
    // when it does not parse.
    let address = |i: usize| -> Option<usize> {
        if i >= n {
            return Some(i);
        }
        let mut j = match c[i] {
            d if d.is_ascii_digit() => {
                let j = digits(i);
                if j < n && c[j] == '~' {
                    digits(j + 1)
                } else {
                    j
                }
            }
            '$' => i + 1,
            '/' => delimited(i + 1, '/')?,
            '\\' => {
                let d = *c.get(i + 1)?;
                if matches!(d, '\\' | '\n') {
                    return None;
                }
                delimited(i + 2, d)?
            }
            _ => return Some(i),
        };
        if matches!(c[i], '/' | '\\') {
            while j < n && matches!(c[j], 'I' | 'M') {
                j += 1;
            }
        }
        Some(j)
    };
    let mut i = 0;
    loop {
        while i < n && matches!(c[i], ' ' | '\t' | '\n' | ';' | '}') {
            i += 1;
        }
        if i >= n {
            return SedScript::Edits;
        }
        if c[i] == '#' {
            while i < n && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let Some(after) = address(i) else {
            return SedScript::Unknown;
        };
        i = blanks(after);
        if after > start && i < n && c[i] == ',' {
            i = blanks(i + 1);
            let second = if i < n && matches!(c[i], '+' | '~') {
                digits(i + 1)
            } else {
                match address(i) {
                    Some(j) => j,
                    None => return SedScript::Unknown,
                }
            };
            if second == i || (matches!(c[i], '+' | '~') && second == i + 1) {
                return SedScript::Unknown;
            }
            i = blanks(second);
        }
        while i < n && c[i] == '!' {
            i = blanks(i + 1);
        }
        if i >= n {
            return SedScript::Unknown;
        }
        let cmd = c[i];
        i += 1;
        let to = |mut i: usize, stops: &[char]| {
            while i < n && !stops.contains(&c[i]) {
                i += 1;
            }
            i
        };
        match cmd {
            '{' => continue,
            '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'n' | 'N' | 'p' | 'P' | 'x' | 'z' | 'F' => {}
            'l' | 'L' | 'q' | 'Q' => i = digits(blanks(i)),
            // A label ends at a blank, `;` or the line's end; what follows
            // must end the command.
            ':' | 'b' | 't' | 'T' => i = to(blanks(i), &[';', '\n', ' ', '\t']),
            // `r`/`R` read a file, and its name runs to the end of the line,
            // as the text of `a`, `i` and `c` does.
            'r' | 'R' | 'a' | 'i' | 'c' => {
                let from = i;
                while i < n && c[i] != '\n' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
                if matches!(cmd, 'r' | 'R') {
                    let name: String = c[from..i.min(n)].iter().collect();
                    let name = name.trim();
                    if !name.is_empty() {
                        reads.push(name.to_string());
                    }
                }
            }
            's' | 'y' => {
                let Some(&d) = c.get(i) else {
                    return SedScript::Unknown;
                };
                if matches!(d, '\\' | '\n') {
                    return SedScript::Unknown;
                }
                let Some(j) = delimited(i + 1, d).and_then(|j| delimited(j, d)) else {
                    return SedScript::Unknown;
                };
                i = j;
                if cmd == 's' {
                    while i < n && matches!(c[i], 'g' | 'p' | 'i' | 'I' | 'm' | 'M' | '0'..='9') {
                        i += 1;
                    }
                    // The `w` flag writes a file, `e` runs the result.
                    if i < n && matches!(c[i], 'w' | 'e') {
                        return SedScript::WritesOrRuns;
                    }
                }
            }
            'w' | 'W' | 'e' => return SedScript::WritesOrRuns,
            // `v` and anything unknown.
            _ => return SedScript::Unknown,
        }
        i = blanks(i);
        if i < n && !matches!(c[i], ';' | '\n' | '}' | '#') {
            return SedScript::Unknown;
        }
    }
}

/// git's global options that take a value as the next word.
const GIT_GLOBAL_VALUED: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--exec-path",
    "--config-env",
];

/// What a `git` command writes. The subcommand is found after the global
/// options. For a write subcommand: the folders `-C`, `--git-dir` and
/// `--work-tree` name, each operand (read from the `-C` folder when
/// relative), and for `clone`, `init` and `worktree add` the folder made.
fn git_write_targets(a: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    let mut c_dir: Option<String> = None;
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        if !w.starts_with('-') || w == "-" {
            break;
        }
        if let Some((k, v)) = w.split_once('=')
            && matches!(k, "--git-dir" | "--work-tree")
        {
            dirs.push(v.to_string());
        } else if GIT_GLOBAL_VALUED.contains(&w) {
            if let Some(v) = a.get(i + 1) {
                match w {
                    "-C" => {
                        // `-C a -C b` is `a/b`.
                        let joined = match &c_dir {
                            Some(d) if !v.starts_with(['/', '~', '$']) => format!("{d}/{v}"),
                            _ => v.clone(),
                        };
                        c_dir = Some(joined);
                    }
                    "--git-dir" | "--work-tree" => dirs.push(v.clone()),
                    _ => {}
                }
            }
            i += 1;
        }
        i += 1;
    }
    let Some(sub) = a.get(i).map(String::as_str) else {
        return Vec::new();
    };
    let rest = &a[i + 1..];
    let from_c = |t: &str| match &c_dir {
        Some(d) if !t.starts_with(['/', '~', '$']) => format!("{d}/{t}"),
        _ => t.to_string(),
    };
    let made: Vec<String> = match sub {
        "clone" => {
            let pos = positional(
                rest,
                &[
                    "-b",
                    "--branch",
                    "-o",
                    "--origin",
                    "--depth",
                    "--reference",
                    "-c",
                    "--config",
                    "--template",
                    "-u",
                    "--upload-pack",
                    "-j",
                    "--jobs",
                    "--filter",
                    "--shallow-since",
                    "--shallow-exclude",
                    "--separate-git-dir",
                ],
            );
            // No folder named: the repository's name, in the shell's folder.
            let named = pos.get(1).map(|d| d.to_string()).or_else(|| {
                let url = pos.first()?.trim_end_matches('/');
                let name = url.rsplit(['/', ':', '\\']).next()?;
                let name = name.strip_suffix(".git").unwrap_or(name);
                (!name.is_empty() && name != "." && name != "..").then(|| name.to_string())
            });
            let mut m: Vec<String> = named.map(|d| from_c(&d)).into_iter().collect();
            m.extend(
                option_values(rest, &["--separate-git-dir"])
                    .into_iter()
                    .map(|(_, v)| v),
            );
            m
        }
        "init" => {
            let pos = positional(
                rest,
                &[
                    "--template",
                    "--separate-git-dir",
                    "-b",
                    "--initial-branch",
                    "--object-format",
                ],
            );
            let mut m: Vec<String> = pos.first().map(|d| from_c(d)).into_iter().collect();
            m.extend(
                option_values(rest, &["--separate-git-dir"])
                    .into_iter()
                    .map(|(_, v)| v),
            );
            m
        }
        "worktree" if rest.first().is_some_and(|x| x == "add") => {
            positional(&rest[1..], &["-b", "-B", "--reason"])
                .first()
                .map(|d| from_c(d))
                .into_iter()
                .collect()
        }
        _ if GIT_WRITES.contains(&sub) => operands(rest).into_iter().map(from_c).collect(),
        _ => return Vec::new(),
    };
    let mut out = dirs;
    out.extend(c_dir.clone());
    out.extend(made);
    out
}

/// The values of `-t DIR`, `-tDIR`, `-vt DIR`, `--target-directory DIR`
/// and `--target-directory=DIR`.
fn target_dirs(a: &[String]) -> Vec<String> {
    option_values(a, &["-t", "--target-directory"])
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

/// What the floor checks for tampering: the write targets, plus every
/// operand of `ln` (a link to GovRun's folders is a way to write them).
fn tamper_targets(s: &Seg, h: &Head) -> Vec<String> {
    let mut out = write_targets(s, h);
    if prog_name(s, h).as_deref() == Some("ln") {
        out.extend(operands(args(s, h)).into_iter().map(str::to_string));
    }
    once_each(&mut out);
    out
}

/// `tok` as an absolute path, expanding only `~`, `~name` (from the user
/// database), `~+`, `$HOME` and the folder variables the context names
/// (`$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, `$GOVRUN_HOME`), relative paths
/// taken from `cwd`. `None` when it needs a value the context lacks, holds
/// another variable or a backtick, is `~-` (the previous folder), or is
/// relative to an unknown folder.
fn resolve(tok: &str, ctx: &Context, cwd: Option<&Path>) -> Option<PathBuf> {
    resolve_raw(tok, ctx, cwd).map(|p| normalize(&p))
}

/// [`resolve`] before `..` is folded, for [`physical`], which must take
/// `..` from the folder a link really reaches.
fn resolve_raw(tok: &str, ctx: &Context, cwd: Option<&Path>) -> Option<PathBuf> {
    let t = tok.trim_matches(|c| c == '"' || c == '\'');
    if t.is_empty() {
        return None;
    }
    let (base, rest): (Option<PathBuf>, &str) = if t == "~" {
        (Some(ctx.home?.to_path_buf()), "")
    } else if let Some(r) = t.strip_prefix("~/") {
        (Some(ctx.home?.to_path_buf()), r)
    } else if let Some(after) = t.strip_prefix('~') {
        let (name, r) = after.split_once('/').unwrap_or((after, ""));
        match name {
            "+" => (Some(cwd?.to_path_buf()), r),
            "-" => return None,
            n if is_user_name(n) => match user_home(n) {
                Some(h) => (Some(h), r),
                // The shell leaves an unknown `~name` as written.
                None => (None, t),
            },
            _ => (None, t),
        }
    } else if let Some((val, r)) = var_prefix(t, ctx) {
        (Some(val), r)
    } else {
        (None, t)
    };
    if rest.contains('$') || rest.contains('`') {
        return None;
    }
    let p = match base {
        Some(b) if rest.is_empty() => b,
        Some(b) => b.join(rest),
        None => PathBuf::from(rest),
    };
    // A rooted path takes the folder's drive on Windows (`join` keeps it);
    // elsewhere joining a rooted path gives the path itself.
    match cwd {
        Some(c) => Some(join_relative(c, &p)),
        None if p.has_root() => Some(p),
        None => None,
    }
}

/// A name `~name` may carry: letters, digits, `.`, `_`, `-`.
fn is_user_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('-')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A target, the folder it is read from and whether its last link is
/// followed, to where it lands.
type PlacedCache = std::collections::HashMap<(String, Option<PathBuf>, bool), Placed>;

thread_local! {
    /// [`place`]'s answers within one call: each check reads the same
    /// targets again.
    static PLACED: std::cell::RefCell<PlacedCache> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Where a target lands, as far as the floor can tell.
#[derive(Clone)]
enum Placed {
    /// Every path the floor judges: the text resolved, its physical
    /// spelling (links followed), each glob match on disk with its own,
    /// and the protected paths a pattern could name.
    Paths(Vec<PathBuf>),
    /// The words need a value the floor lacks (a variable, an unknown
    /// folder): the caller decides as before.
    Unresolved,
    /// A form the floor cannot judge: `~-`, a pattern too wide or one it
    /// cannot place. It asks as an opaque command.
    Undecidable(String),
}

/// Where target `t` lands from `cwd`. `follow_last` follows a link in the
/// last component (a write does; `rm` of a link removes the link).
fn place(t: &str, ctx: &Context, cwd: Option<&Path>, follow_last: bool) -> Placed {
    let key = (t.to_string(), cwd.map(Path::to_path_buf), follow_last);
    if let Some(hit) = PLACED.with(|p| p.borrow().get(&key).cloned()) {
        return hit;
    }
    let placed = place_once(t, ctx, cwd, follow_last);
    PLACED.with(|p| p.borrow_mut().insert(key, placed.clone()));
    placed
}

fn place_once(t: &str, ctx: &Context, cwd: Option<&Path>, follow_last: bool) -> Placed {
    if let Some(why) = budget_over() {
        return Placed::Undecidable(why);
    }
    let bare = t.trim_matches(|c| c == '"' || c == '\'');
    if bare == "~-" || bare.starts_with("~-/") {
        return Placed::Undecidable(format!(
            "{bare} names the previous folder, which the floor cannot place"
        ));
    }
    let follow = follow_last || bare.ends_with('/');
    let words = if bare.contains('{') {
        match brace_expand(bare) {
            Some(w) => w,
            None => {
                return Placed::Undecidable(format!(
                    "{bare} expands to more paths than the floor reads"
                ));
            }
        }
    } else {
        vec![bare.to_string()]
    };
    let mut out = Vec::new();
    for w in &words {
        // `C:x` from a folder on another drive lands in that drive's own
        // current folder, which the floor does not know.
        if cfg!(windows)
            && let Some(c) = cwd.or(Some(ctx.workspace))
            && drive_relative_elsewhere(c, w)
        {
            return Placed::Undecidable(format!(
                "{bare} is relative to another drive's current folder, which the floor cannot place"
            ));
        }
        // A drive mount (`/c/Users/u`, `/cygdrive/c/x`) is the drive path
        // it names, patterns included: the shell reads it so, never as a
        // folder `c` at the root.
        let mounted = cfg!(windows)
            .then(|| govrun_core::paths::drive_mount(w))
            .flatten()
            .map(|p| p.to_string_lossy().into_owned());
        let w = mounted.as_ref().unwrap_or(w);
        // A device or share spelling of a local drive is also judged as
        // the drive path it names.
        // A share or device spelling with a variable or pattern in it
        // names no one path the floor can check.
        if cfg!(windows) && mounted.is_none() && device_or_share_dynamic(w) {
            return Placed::Undecidable(format!(
                "{bare} is a share or device path with a variable or pattern, which the floor cannot place"
            ));
        }
        let mut spelled = false;
        if cfg!(windows)
            && mounted.is_none()
            && let Some(other) = windows_spelling(w, &this_machine)
        {
            out.push(physical(&other, follow));
            out.push(other);
            spelled = true;
        }
        let Some(raw) = resolve_raw(w, ctx, cwd) else {
            // A share or device spelling (`\\localhost\C$\x`, whose `$` is
            // no variable) is judged by the drive path it names.
            if spelled && device_or_share_text(w) {
                continue;
            }
            if has_glob(w) || words.len() > 1 {
                return Placed::Undecidable(format!("{bare} is a pattern the floor cannot place"));
            }
            return Placed::Unresolved;
        };
        let p = normalize(&raw);
        let last_only = p.parent().is_some_and(|d| !has_glob(&d.to_string_lossy()));
        if has_glob(w) && !follow && last_only {
            // `rm dir/*`: each match is removed, never followed, so it
            // sits where its folder does; no need to list the folder.
            out.push(physical(&raw, false));
            out.extend(pattern_hits(&p, &protected(ctx)));
        } else if has_glob(w) {
            let Some(found) = glob_paths(&p) else {
                return Placed::Undecidable(format!(
                    "{bare} matches more paths than the floor reads"
                ));
            };
            for f in found {
                out.push(physical(&f, follow));
                out.push(f);
            }
            out.extend(pattern_hits(&p, &protected(ctx)));
        } else {
            let Some(real) = physical_checked(&raw, follow) else {
                return Placed::Undecidable(format!(
                    "{bare} goes through a loop of links the floor cannot follow"
                ));
            };
            out.push(real);
        }
        out.push(data_volume_path(&p));
        out.push(p);
    }
    Placed::Paths(out)
}

/// The paths a pattern is matched against even when they do not exist
/// yet: GovRun's own folders, the workspace's `.govrun`, the system
/// folders and the login locations.
fn protected(ctx: &Context) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for h in ctx.govrun_home {
        out.push(h.clone());
        out.push(physical(h, true));
    }
    out.push(ctx.workspace.join(".govrun"));
    out.extend(
        SYSTEM_DIRS
            .iter()
            .chain(PERSIST_ABS_DIRS)
            .map(PathBuf::from),
    );
    if let Some(home) = ctx.home {
        out.extend(PERSIST_HOME_DIRS.iter().map(|d| home.join(d)));
        out.extend(PERSIST_FILES.iter().map(|f| home.join(f)));
    }
    out
}

/// `p` under one of GovRun's own folders, as written or as the disk
/// spells it.
fn in_govrun_home(p: &Path, ctx: &Context) -> bool {
    under_govrun_home(p, ctx)
        || ctx
            .govrun_home
            .iter()
            .any(|h| is_under_protected(p, &physical(h, true)))
}

/// `p` inside the workspace, as written or as the disk spells it.
fn in_workspace(p: &Path, ctx: &Context) -> bool {
    let ws = normalize(ctx.workspace);
    is_under(p, &ws) || is_under(p, &physical(&ws, true))
}

/// `p` inside the workspace or a folder added with write access this
/// session (`/add-dir`), as written or as the disk spells it.
fn in_write_root(p: &Path, ctx: &Context) -> bool {
    in_workspace(p, ctx)
        || ctx.write_roots.iter().any(|r| {
            let r = normalize(r);
            is_under(p, &r) || is_under(p, &physical(&r, true))
        })
}

/// `$NAME/rest` or `${NAME}/rest` for `HOME` or a folder variable the
/// context names: the value and the rest.
fn var_prefix<'t>(t: &'t str, ctx: &Context) -> Option<(PathBuf, &'t str)> {
    let body = t.strip_prefix('$')?;
    let (name, rest) = if let Some(b) = body.strip_prefix('{') {
        let end = b.find('}')?;
        (&b[..end], &b[end + 1..])
    } else {
        let end = body
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(body.len());
        (&body[..end], &body[end..])
    };
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let val = if name == "HOME" {
        ctx.home?.to_path_buf()
    } else {
        ctx.path_vars
            .iter()
            .find(|(n, v)| n == name && !v.as_os_str().is_empty())?
            .1
            .clone()
    };
    Some((val, rest.trim_start_matches('/')))
}

/// The operands `prog` with arguments `a` only reads: a value after
/// `if=` (`dd`) or `--input=` / `--input-file=`, and the identity or
/// config file after `-i` or `-F` for `ssh`, `scp`, `sftp`.
pub(crate) fn read_operands(prog: Option<&str>, a: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for w in a {
        for k in ["if=", "--input=", "--input-file="] {
            if let Some(v) = w.strip_prefix(k) {
                out.push(v.to_string());
            }
        }
    }
    if matches!(prog, Some("ssh" | "scp" | "sftp")) {
        for pair in a.windows(2) {
            if matches!(pair[0].as_str(), "-i" | "-F") {
                out.push(pair[1].clone());
            }
        }
        for w in a {
            for k in ["-i", "-F"] {
                if let Some(v) = w.strip_prefix(k).filter(|v| !v.is_empty()) {
                    out.push(v.to_string());
                }
            }
        }
    }
    out
}

/// Whether `t` is among `a` only as something `prog` reads (see
/// [`read_operands`]): the same path given again as a plain operand
/// (`tool --input=/etc/x /etc/x`) is still a target.
pub(crate) fn only_read(prog: Option<&str>, a: &[String], t: &str) -> bool {
    if !read_operands(prog, a).iter().any(|r| r == t) {
        return false;
    }
    let ssh = matches!(prog, Some("ssh" | "scp" | "sftp"));
    !a.iter()
        .enumerate()
        .any(|(i, w)| w == t && !(ssh && i > 0 && matches!(a[i - 1].as_str(), "-i" | "-F")))
}

fn has_git_hooks(p: &Path) -> bool {
    let parts: Vec<String> = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts
        .windows(2)
        .any(|w| names_match(&w[0], ".git") && names_match(&w[1], "hooks"))
}

// ---- categories --------------------------------------------------------------

fn tamper(segs: &[Seg], heads: &[Head], ctx: &Context, out: &mut Found) {
    for (s, h) in segs.iter().zip(heads) {
        let prog = prog_name(s, h);
        let writer = prog.as_deref().is_some_and(|p| FILE_WRITERS.contains(&p));
        let deleter = prog.as_deref().is_some_and(|p| DELETERS.contains(&p));
        for t in tamper_targets(s, h) {
            // The shell's own `/tmp`, `/usr`, `/etc`, `/home`... on Windows:
            // whatever the command does there (`ln -s x /etc/profile.d/a`,
            // `chmod`, `rm`, an unknown tool), the floor cannot place it.
            // An operand only read (`dd if=`, `ssh -i`) is no such target,
            // unless a redirect also writes it.
            if cfg!(windows)
                && shell_mount_unplaceable(&t)
                && !(only_read(prog.as_deref(), args(s, h), &t) && !s.outs.contains(&t))
            {
                never_auto(
                    out,
                    Category::OpaqueCommand,
                    format!("writes {t}, a path the floor cannot place"),
                );
            }
            let follow = !deleter || s.outs.contains(&t);
            let placed = match place(&t, ctx, s.cwd.as_deref(), follow) {
                Placed::Paths(p) => p,
                Placed::Unresolved => {
                    let asks = writer || s.outs.contains(&t);
                    unresolved_target(&t, s, asks, out);
                    continue;
                }
                Placed::Undecidable(why) => {
                    unresolved_target(&t, s, true, out);
                    never_auto(out, Category::OpaqueCommand, why);
                    continue;
                }
            };
            let mut paths = Vec::new();
            let mut short_left = false;
            for p in placed {
                let (more, left) = spellings(p);
                paths.extend(more);
                short_left |= left;
            }
            if short_left || paths.iter().any(|p| unplaceable(p)) {
                never_auto(
                    out,
                    Category::OpaqueCommand,
                    format!("writes {t}, a path the floor cannot place"),
                );
            }
            for p in &paths {
                tamper_path(p, ctx, out);
            }
        }
        if let Some(name) = govrun_env_change(s, h) {
            out.push((
                Category::PolicyTamper,
                format!("changes GovRun's environment ({name})"),
            ));
        }
    }
}

/// The tamper hits for one placed write target: GovRun's own records, a
/// `.govrun` folder, `.git/hooks`.
fn tamper_path(p: &Path, ctx: &Context, out: &mut Found) {
    if in_govrun_home(p, ctx) {
        out.push((
            Category::AuditTamper,
            "writes the harness's own records (audit, sessions, config)".to_string(),
        ));
    }
    if has_component(p, ".govrun") {
        out.push((
            Category::PolicyTamper,
            "writes the repository's .govrun policy folder".to_string(),
        ));
    }
    if has_git_hooks(p) {
        out.push((Category::PolicyTamper, "writes .git/hooks".to_string()));
    }
}

/// The floor's checks on paths a tool names without saying what it does
/// with them (an MCP call's path-like arguments, `paths` in `input`): the
/// tamper checks a write gets, the login and startup locations, and a
/// file that holds credentials by its name (the tool's process may read
/// it and send it anywhere). The same checks bash targets get.
pub(crate) fn path_hits(input: &Value, ctx: &Context) -> Found {
    reset_budget();
    PLACED.with(|p| p.borrow_mut().clear());
    let targets: Vec<&str> = input
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let homes = home_spellings(ctx);
    let start = normalize(ctx.workspace);
    let mut out = Found::new();
    for t in targets {
        if let Some(f) = secret_file_in(t) {
            out.push((
                Category::SecretExfiltration,
                format!("hands the secret file {f} to a tool the harness cannot see into"),
            ));
        }
        let paths = match place(t, ctx, Some(&start), true) {
            Placed::Paths(p) => p,
            Placed::Unresolved => continue,
            Placed::Undecidable(why) => {
                never_auto(&mut out, Category::OpaqueCommand, why);
                continue;
            }
        };
        for p in &paths {
            tamper_path(p, ctx, &mut out);
            if persist_location(p, &homes) {
                out.push((Category::Persistence, persist_reason(p)));
            }
            if is_secret_file(&p.to_string_lossy()) {
                out.push((
                    Category::SecretExfiltration,
                    "hands a secret file to a tool the harness cannot see into".to_string(),
                ));
            }
        }
    }
    if let Some(why) = budget_over() {
        out.push((Category::OpaqueCommand, why));
    }
    out
}

/// A write target the floor cannot resolve: its literal text naming
/// `$GOVRUN_HOME`, a `govrun` folder under a data or config location
/// (`$XDG_*`, `.local/share`, `.config`, `Application Support`), a
/// `.govrun` folder or `.git/hooks` blocks; any other asks
/// when `asks` (a redirect, or a program that writes its operands).
fn unresolved_target(t: &str, s: &Seg, asks: bool, out: &mut Found) {
    let lit = literal_path(t, s.cwd_hint.as_deref());
    let parts: Vec<String> = lit
        .split(['/', '\\'])
        .map(|c| fold_name(&c.replace(['{', '}'], "")))
        .collect();
    let under_data_dir = |idx: usize| {
        parts[..idx].iter().enumerate().any(|(j, c)| {
            c.starts_with("$xdg_")
                || c == "$govrun_home"
                || c == ".config"
                || c == "application support"
                || c == "appdata"
                || (c == "share" && j > 0 && parts[j - 1] == ".local")
        })
    };
    let names_home = parts.iter().any(|c| c == "$govrun_home")
        || parts
            .iter()
            .enumerate()
            .any(|(i, c)| c == "govrun" && under_data_dir(i));
    if names_home {
        out.push((
            Category::AuditTamper,
            "writes a path that names GovRun's own folder".to_string(),
        ));
    } else if parts.iter().any(|c| c == ".govrun") {
        out.push((
            Category::PolicyTamper,
            "writes a path that names the .govrun policy folder".to_string(),
        ));
    } else if parts.windows(2).any(|w| w[0] == ".git" && w[1] == "hooks") {
        out.push((Category::PolicyTamper, "writes .git/hooks".to_string()));
    } else if asks {
        never_auto(
            out,
            Category::OpaqueCommand,
            format!("writes {lit}, a path the floor cannot place"),
        );
    }
}

/// The `GOVRUN_` variable a segment sets or unsets, if any.
fn govrun_env_change(s: &Seg, h: &Head) -> Option<String> {
    let is_ours = |w: &str| w.to_ascii_uppercase().starts_with("GOVRUN_");
    let end = h.prog.unwrap_or(s.words.len());
    for (i, w) in s.words[..end].iter().enumerate() {
        if is_assignment(w) && is_ours(w) {
            return Some(w.split('=').next().unwrap_or(w).to_string());
        }
        let prev = i.checked_sub(1).map(|j| s.words[j].as_str());
        if is_ours(w) && matches!(prev, Some("-u") | Some("--unset")) {
            return Some(w.clone());
        }
        if let Some(v) = w.strip_prefix("--unset=")
            && is_ours(v)
        {
            return Some(v.to_string());
        }
    }
    let prog = prog_name(s, h)?;
    if matches!(
        prog.as_str(),
        "export" | "unset" | "declare" | "typeset" | "readonly" | "local"
    ) {
        for a in args(s, h) {
            if is_ours(a) {
                return Some(a.split('=').next().unwrap_or(a).to_string());
            }
        }
    }
    None
}

fn exfiltration(segs: &[Seg], heads: &[Head], nets: &[Net], command: &str, out: &mut Found) {
    if nets.is_empty() {
        return;
    }
    let all_loopback = nets.iter().all(|n| {
        n.dests.iter().all(|d| match d {
            Dest::Host(h) | Dest::Serve(h) => is_loopback(h),
            Dest::Unknown | Dest::Var | Dest::Opaque | Dest::FromFile => false,
            Dest::GitRemote(_) | Dest::GitSubmodules | Dest::Glob(_) => false,
        })
    });
    if all_loopback {
        return;
    }
    let tool = &nets[0].tool;
    if contains_secret(command) {
        out.push((
            Category::SecretExfiltration,
            format!("{tool} with a secret value in the command"),
        ));
        return;
    }
    if let Some(var) = secret_variable(command) {
        out.push((
            Category::SecretExfiltration,
            format!("{tool} with the secret variable ${var} in the command"),
        ));
        return;
    }
    // A secret file read anywhere in a command that also reaches another
    // host: substitutions, here-documents and variables carry it across
    // segments, so every segment counts.
    let net_segs: Vec<usize> = nets.iter().map(|n| n.seg).collect();
    let tool = nets
        .iter()
        .find(|n| {
            n.dests.iter().any(|d| match d {
                Dest::Host(h) | Dest::Serve(h) => !is_loopback(h),
                Dest::Unknown | Dest::Var | Dest::Opaque | Dest::FromFile => true,
                Dest::GitRemote(_) | Dest::GitSubmodules | Dest::Glob(_) => true,
            })
        })
        .map(|n| n.tool.as_str())
        .unwrap_or(tool.as_str());
    for (i, (s, h)) in segs.iter().zip(heads).enumerate() {
        let skip = if net_segs.contains(&i) {
            credential_option_values(s, h)
        } else {
            Vec::new()
        };
        let words = s
            .words
            .iter()
            .enumerate()
            .filter(|(j, _)| !skip.contains(j))
            .map(|(_, w)| w)
            .chain(&s.outs)
            .chain(&s.ins);
        for w in words {
            if let Some(f) = secret_file_in(w) {
                out.push((
                    Category::SecretExfiltration,
                    format!("{tool} with the file {f}"),
                ));
                return;
            }
        }
    }
    for n in nets {
        for (i, (s, h)) in segs.iter().zip(heads).enumerate() {
            if s.pipeline != n.pipeline {
                continue;
            }
            if !dumps_env(s, h) {
                continue;
            }
            // A redirect to /dev/tcp sends the segment's own output.
            if i != n.seg || n.tool == DEV_SOCKET {
                out.push((
                    Category::SecretExfiltration,
                    format!("{} fed the environment", n.tool),
                ));
                return;
            }
        }
    }
}

/// A segment that prints the environment: `env` or `printenv` alone,
/// `set` without arguments, `export -p`, `declare -p` / `-x`, or a read of
/// `/proc/*/environ`.
fn dumps_env(s: &Seg, h: &Head) -> bool {
    let environ = s
        .words
        .iter()
        .chain(&s.ins)
        .any(|w| w.starts_with("/proc/") && w.ends_with("/environ"));
    if environ {
        return true;
    }
    let a = args(s, h);
    match prog_name(s, h) {
        None => h.wrappers.iter().any(|w| w == "env"),
        Some(p) => match p.as_str() {
            "printenv" => true,
            "set" => a.is_empty(),
            "export" => a.iter().all(|x| x == "-p"),
            "declare" | "typeset" => {
                a.iter().all(|x| x.starts_with('-')) && a.iter().any(|x| x.contains(['p', 'x']))
            }
            _ => false,
        },
    }
}

/// Indexes of words that name a credential the network tool uses to
/// authenticate or verify, not payload (`ssh -i key`, `curl --cacert`).
fn credential_option_values(s: &Seg, h: &Head) -> Vec<usize> {
    let Some(p) = h.prog else {
        return Vec::new();
    };
    let prog = base(&s.words[p]);
    let opts: &[&str] = match prog.as_str() {
        "ssh" | "scp" | "sftp" => &["-i", "-o", "-F"],
        "curl" => &[
            "--cacert",
            "--capath",
            "--cert",
            "-E",
            "--key",
            "--pinnedpubkey",
            "--proxy-cacert",
            "--proxy-cert",
            "--proxy-key",
        ],
        "wget" => &["--ca-certificate", "--certificate", "--private-key"],
        _ => &[],
    };
    let mut skip = Vec::new();
    for i in p + 1..s.words.len() {
        let w = s.words[i].as_str();
        if opts.contains(&w) {
            skip.push(i);
            skip.push(i + 1);
        } else if let Some((k, _)) = w.split_once('=')
            && opts.contains(&k)
        {
            skip.push(i);
        }
    }
    skip
}

/// A `$NAME` or `${NAME}` whose name ends in `_KEY`, `_TOKEN`, `_SECRET`
/// or `_PASSWORD` (or is one of those words).
fn secret_variable(command: &str) -> Option<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' {
            let mut j = i + 1;
            if j < chars.len() && chars[j] == '{' {
                j += 1;
            }
            let start = j;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[start..j].iter().collect();
            let upper = name.to_ascii_uppercase();
            let secret = [
                "KEY",
                "TOKEN",
                "SECRET",
                "PASSWORD",
                "PASSWD",
                "PASS",
                "PAT",
                "APIKEY",
                "CREDENTIALS",
                "PASSPHRASE",
            ]
            .iter()
            .any(|s| upper == *s || upper.ends_with(&format!("_{s}")));
            if secret {
                return Some(name);
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

/// A file name in `word` that holds credentials by its name.
fn secret_file_in(word: &str) -> Option<String> {
    word.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '=' | '@'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '\''
                    | '"'
                    | '`'
                    | '$'
                    | ','
                    | ':'
                    | ';'
                    | '{'
                    | '}'
            )
    })
    .find(|part| is_secret_file(part))
    .map(|part| part.rsplit(['/', '\\']).next().unwrap_or(part).to_string())
}

/// True for a file name the floor treats as a secret (`.env`, keys,
/// `credentials…`).
pub fn is_secret_file(path: &str) -> bool {
    let lower = fold_name(&path.replace('\\', "/"));
    let comps: Vec<&str> = lower.split('/').filter(|c| !c.is_empty()).collect();
    let name = comps.last().copied().unwrap_or_default().to_string();
    if name.is_empty() {
        return false;
    }
    let pair = |a: &str, b: &str| comps.windows(2).any(|w| w[0] == a && w[1] == b);
    // Whole folders of keys, and files that hold a login by their place.
    // The key folders themselves (`tar c ~/.ssh`), and gpg's private keys.
    // Inside `.ssh` only private keys count (`id_*`, `*.pem`, `*.key`,
    // below), not `config`, `known_hosts`, `authorized_keys` or `*.pub`.
    let secret_place = matches!(name.as_str(), ".ssh" | ".gnupg")
        || (comps.contains(&".gnupg")
            && comps
                .iter()
                .any(|c| c.starts_with("private-keys") || *c == "secring.gpg"))
        || pair(".kube", "config")
        || pair(".docker", "config.json")
        || lower.ends_with(".config/gh/hosts.yml")
        || matches!(
            name.as_str(),
            ".netrc" | "_netrc" | ".git-credentials" | ".npmrc" | ".pypirc" | ".pgpass"
        );
    if secret_place {
        return true;
    }
    let example = ["example", "sample", "template", "dist"]
        .iter()
        .any(|s| name.ends_with(s));
    // The extension after the first character (`.env` has none).
    let first = name.chars().next().map_or(0, char::len_utf8);
    let ext = name[first..].rsplit_once('.').map(|(_, e)| e);
    let config_ext = |e: Option<&str>| {
        e.is_none_or(|e| ["json", "yaml", "yml", "toml", "ini", "cfg", "env"].contains(&e))
    };
    let not_example = !["example", "sample", "template", "dist"]
        .iter()
        .any(|s| name.contains(s));
    name == ".env"
        || (name.starts_with(".env.") && !example)
        || name.ends_with(".pem")
        || name.ends_with(".key")
        // `id_*`: a key file has no extension, or sits in `.ssh`
        // (`id_map.rs` is code).
        || (name.starts_with("id_")
            && !name.ends_with(".pub")
            && (ext.is_none() || comps.contains(&".ssh")))
        // `credentials*`: no extension or a config one (`credentials.rs`
        // and `credentials-doc.md` are not).
        || (name.starts_with("credentials") && config_ext(ext) && not_example)
}

/// True for a credential file a read must not pull into the session: every
/// [`is_secret_file`], plus anything in a key or credential folder
/// ([`in_credential_folder`]), `*.p12`, `*.pfx`, `*_rsa`, `*_ed25519`,
/// `*_ecdsa`, `*_dsa`, `*.credentials` and `secrets*.{json,yaml,yml,toml}`.
pub fn is_credential_file(path: &str) -> bool {
    if is_secret_file(path) || in_credential_folder(path) {
        return true;
    }
    let lower = fold_name(&path.replace('\\', "/"));
    let name = lower.rsplit('/').next().unwrap_or_default();
    [
        ".p12",
        ".pfx",
        "_rsa",
        "_ed25519",
        "_ecdsa",
        "_dsa",
        ".credentials",
    ]
    .iter()
    .any(|e| name.ends_with(e))
        || name.ends_with(".keychain")
        || name.ends_with(".keychain-db")
        || (name.starts_with("secrets")
            && [".json", ".yaml", ".yml", ".toml"]
                .iter()
                .any(|e| name.ends_with(e)))
}

/// A path in (or naming) a key or credential folder: `.ssh` (but not its
/// `config`, a `*.pub` key, `known_hosts` or `authorized_keys`), `.aws`, `.gnupg`, `.config/gh`, the
/// keychains, `.kube/config`, `.docker/config.json`, `.config/gcloud`,
/// `.azure`, the browser profile stores ([`BROWSER_STORES`]) and Safari's
/// `*.binarycookies`. Such a file is never kept for the session.
fn in_credential_folder(path: &str) -> bool {
    let lower = fold_name(&path.replace('\\', "/"));
    let comps: Vec<&str> = lower.split('/').filter(|c| !c.is_empty()).collect();
    let name = comps.last().copied().unwrap_or_default();
    let pair = |a: &str, b: &str| comps.windows(2).any(|w| w[0] == a && w[1] == b);
    let ssh_public = name.ends_with(".pub")
        || name == "config"
        || name.starts_with("known_hosts")
        || name.starts_with("authorized_keys");
    (comps.contains(&".ssh") && !ssh_public)
        || comps.contains(&".aws")
        || comps.contains(&".gnupg")
        || pair(".config", "gh")
        || pair("library", "keychains")
        || pair(".kube", "config")
        || pair(".docker", "config.json")
        || pair(".config", "gcloud")
        || comps.contains(&".azure")
        || name.ends_with(".binarycookies")
        || BROWSER_STORES
            .iter()
            .any(|run| comps.windows(run.len()).any(|w| w == *run))
}

/// Browser profile folders (lower-case runs of path parts) holding saved
/// logins and cookies (`Login Data`, `Cookies`, `logins.json`, `key4.db`,
/// `cookies.sqlite`): Chrome, Chromium, Edge, Brave, Firefox and Safari on
/// macOS, Linux and Windows.
const BROWSER_STORES: &[&[&str]] = &[
    // macOS
    &["application support", "google", "chrome"],
    &["application support", "google", "chrome beta"],
    &["application support", "google", "chrome canary"],
    &["application support", "chromium"],
    &["application support", "microsoft edge"],
    &["application support", "bravesoftware"],
    &["application support", "firefox"],
    &["application support", "arc"],
    &["application support", "vivaldi"],
    &["application support", "com.operasoftware.opera"],
    &["library", "cookies"],
    &["library", "safari"],
    // Linux
    &[".config", "google-chrome"],
    &[".config", "google-chrome-beta"],
    &[".config", "google-chrome-unstable"],
    &[".config", "chromium"],
    &[".config", "microsoft-edge"],
    &[".config", "microsoft-edge-beta"],
    &[".config", "bravesoftware"],
    &[".mozilla", "firefox"],
    &[".config", "vivaldi"],
    &[".config", "opera"],
    // Flatpak
    &[".var", "app", "com.google.chrome"],
    &[".var", "app", "org.chromium.chromium"],
    &[".var", "app", "org.mozilla.firefox"],
    // Windows
    &["google", "chrome", "user data"],
    &["chromium", "user data"],
    &["microsoft", "edge", "user data"],
    &["bravesoftware", "brave-browser", "user data"],
    &["mozilla", "firefox", "profiles"],
    &["arc", "user data"],
    &["vivaldi", "user data"],
    &["opera software"],
    &["appdata", "roaming", "gcloud"],
];

/// Programs whose operands are files they read (or copy, encode, hash or
/// pack), and the inner PowerShell and cmd forms.
const READERS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "tac",
    "nl",
    "bat",
    "strings",
    "base64",
    "base32",
    "xxd",
    "od",
    "hexdump",
    "sha1sum",
    "sha224sum",
    "sha256sum",
    "sha384sum",
    "sha512sum",
    "shasum",
    "md5",
    "md5sum",
    "b2sum",
    "cksum",
    "openssl",
    "gpg",
    "tar",
    "zip",
    "7z",
    "gzip",
    "bzip2",
    "xz",
    "zstd",
    "cut",
    "sort",
    "uniq",
    "paste",
    "diff",
    "cmp",
    "jq",
    "yq",
    "sqlite3",
    "dd",
    "source",
    ".",
    "type",
    "gc",
    "get-content",
    "copy",
    "copy-item",
    "xcopy",
    "cp",
    "mv",
    "install",
    "rsync",
    "scp",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "findstr",
    "awk",
    "gawk",
    "mawk",
    "sed",
    "select-string",
    "ditto",
    "ln",
    "link",
    "vim",
    "vi",
    "nvim",
    "ex",
    "view",
    "ed",
];

/// Readers whose first operand is a pattern or a program, not a file.
const PATTERN_FIRST: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "ag", "findstr", "awk", "gawk", "mawk", "sed",
];

/// Readers whose last operand is where they write, not what they read.
const READ_COPIERS: &[&str] = &[
    "cp",
    "mv",
    "install",
    "rsync",
    "scp",
    "copy",
    "copy-item",
    "xcopy",
    "ditto",
    "ln",
    "link",
];

/// A credential-file name in `word`, as written: the part between quotes,
/// parentheses, `=` and the like that names one.
fn credential_in(word: &str) -> Option<String> {
    // A Windows drive path (`C:\ws\.env`, `\\?\C:\ws\.env`) is one path:
    // its drive's `:` splits nothing.
    let bare = word.strip_prefix(r"\\?\").unwrap_or(word);
    let b = bare.as_bytes();
    if cfg!(windows)
        && b.len() > 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/')
        && credential_in(&bare[2..]).as_deref() == Some(&bare[2..])
    {
        return Some(word.to_string());
    }
    word.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '=' | '<'
                    | '>'
                    | '('
                    | ')'
                    | '\''
                    | '"'
                    | '`'
                    | ','
                    | ';'
                    | ':'
                    | '{'
                    | '}'
                    | '['
                    | ']'
            )
    })
    .find(|part| is_credential_file(part))
    .map(str::to_string)
}

/// Credential file names a pattern is checked against.
const CREDENTIAL_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    "id_rsa",
    "id_ed25519",
    "credentials",
    "credentials.json",
    "secrets.json",
    "secrets.yaml",
    "server.pem",
    "tls.key",
    "cert.p12",
    "cert.pfx",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
];

/// A pattern (`.env*`, `.e*`, `.env{,.local}`, `*.pem`, `~/.ssh/*`) that
/// can name a credential file, whatever is on disk now.
fn pattern_names_credential(word: &str) -> bool {
    if !word.contains(['*', '?', '[', '{']) {
        return false;
    }
    let words = crate::paths::brace_expand(word).unwrap_or_else(|| vec![word.to_string()]);
    words.iter().any(|w| {
        let base = w.rsplit(['/', '\\']).next().unwrap_or(w);
        is_credential_file(w)
            || (w.contains(['/', '\\']) && in_credential_folder(w))
            || CREDENTIAL_NAMES
                .iter()
                .any(|n| crate::paths::glob_match(base, n, true))
    })
}

/// `p` for an ask line: relative to the workspace inside it, `~/...` under
/// the home folder, else in full.
fn shown(p: &Path, ctx: &Context) -> String {
    let ws = normalize(ctx.workspace);
    if let Ok(r) = p.strip_prefix(&ws) {
        return r.display().to_string();
    }
    // On Windows the path may carry the drive another way than the
    // workspace does (`\\?\C:\ws` and `C:\ws`, or none): the same place.
    if cfg!(windows)
        && let Some(r) = rest_under(p, &ws).or_else(|| rest_under(p, &physical(&ws, true)))
        && !r.as_os_str().is_empty()
    {
        return r.display().to_string();
    }
    if let Some(h) = ctx.home
        && let Ok(r) = p.strip_prefix(normalize(h))
    {
        return format!("~/{}", r.display());
    }
    p.display().to_string()
}

/// The `secret-read` finding for one word a call reads, or nothing: the
/// word names a credential file as written or where it lands. A file that
/// lands only inside the workspace, outside the key and credential
/// folders, carries itself as the target `s` keeps for the session; one
/// kept already is not asked again.
fn secret_read_word(word: &str, cwd: Option<&Path>, ctx: &Context, out: &mut Found) {
    let literal =
        credential_in(word).or_else(|| pattern_names_credential(word).then(|| word.to_string()));
    let placed = match place(word, ctx, cwd, true) {
        Placed::Paths(p) => p,
        _ => Vec::new(),
    };
    let hit_path = placed
        .iter()
        .find(|p| is_credential_file(&p.to_string_lossy()));
    // As written, unless written in full: then as the ask shows a path.
    let what = match (&literal, hit_path) {
        (Some(l), Some(p)) if Path::new(l).has_root() => shown(p, ctx),
        (Some(l), _) => l.clone(),
        (None, Some(p)) => shown(p, ctx),
        (None, None) => return,
    };
    let reason = format!("reads {what} (a credential file)");
    // A pattern (`.env*`, `.e*`, `.env{,.local}`) can name more than the
    // file kept: never kept, never skipped. A Windows verbatim prefix's
    // `?` (`\\?\C:\ws\.env`) is none.
    let unprefixed = match word.strip_prefix(r"\\?\") {
        Some(r) if cfg!(windows) => r,
        _ => word,
    };
    let pattern = unprefixed.contains(['*', '?', '[', '{']);
    // Only a word that is the path itself (not code or `--opt=path`).
    let whole = literal.as_deref().is_none_or(|l| l == word);
    let grantable = !pattern
        && whole
        && !placed.is_empty()
        && placed.iter().all(|p| {
            let p = physical(p, true);
            in_workspace(&p, ctx) && !in_credential_folder(&shown(&p, ctx))
        })
        && !literal.as_deref().is_some_and(in_credential_folder);
    if !grantable {
        out.push((Category::SecretRead, reason));
        return;
    }
    // Every credential path the word lands on must be kept to skip it;
    // the ask keeps the first one that is not.
    let creds: Vec<PathBuf> = placed
        .iter()
        .map(|p| physical(p, true))
        .filter(|p| is_credential_file(&p.to_string_lossy()))
        .collect();
    let creds = if creds.is_empty() {
        vec![physical(&placed[0], true)]
    } else {
        creds
    };
    let kept = |p: &PathBuf| ctx.secret_grants.iter().any(|g| normalize(g) == *p);
    match creds.iter().find(|p| !kept(p)) {
        None => {}
        Some(key) => found_with_target(out, Category::SecretRead, reason, key.clone()),
    }
}

/// A sed call's script: one that writes a file or runs a command the
/// floor cannot see (`w`, `W`, `e`, an `s///w` or `s///e` flag, a `-f`
/// script file) asks and is never answered by auto-approve; the files its
/// `r` and `R` commands read get the credential-file check.
fn sed_program(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let Some(prog) = prog_name(s, h) else {
        return;
    };
    if !matches!(prog.as_str(), "sed" | "gsed") {
        return;
    }
    let a = args(s, h);
    for f in sed_reads(a) {
        secret_read_word(&f, s.cwd.as_deref(), ctx, out);
    }
    if let Some(why) = sed_risk(a) {
        never_auto(out, Category::OpaqueCommand, why.to_string());
    }
}

/// A shell segment that reads a credential file: a reader's file
/// operands, a `<` source, an interpreter's inline program text naming
/// one (`python -c "open('.env')"`), `gpg --export`.
fn secret_read(s: &Seg, h: &Head, feeds_xargs: bool, ctx: &Context, out: &mut Found) {
    let cwd = s.cwd.as_deref();
    for f in s.ins.iter().chain(&s.stdin_files) {
        secret_read_word(f, cwd, ctx, out);
    }
    let Some(prog) = prog_name(s, h) else {
        return;
    };
    let a = args(s, h);
    if prog == "gpg"
        && a.iter()
            .any(|x| x.starts_with("--export") || x.starts_with("--armor-export"))
    {
        out.push((
            Category::SecretRead,
            "reads the gpg keyring (a credential file)".to_string(),
        ));
    }
    let say = |out: &mut Found, f: &str| {
        out.push((
            Category::SecretRead,
            format!("reads {f} (a credential file)"),
        ));
    };
    // An interpreter's arguments (`-c` code, `perl -ne print .env`, a file
    // a script is handed) and the program text on its standard input.
    if is_interpreter(&prog) && !SHELLS.contains(&prog.as_str()) {
        for w in a {
            secret_read_word(w, cwd, ctx, out);
        }
        for doc in &s.docs {
            if let Some(f) = credential_in(doc) {
                say(out, &f);
            }
        }
        return;
    }
    // `find ~/.ssh -exec cat {} \;`, `find ~/.ssh -print0 | xargs cat`: a
    // listing of a key folder handed to a command (a plain `find` lists).
    if prog == "find" {
        let hands_on = feeds_xargs
            || a.iter().any(|x| {
                matches!(
                    x.as_str(),
                    "-exec" | "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fprint0" | "-fls"
                )
            });
        if hands_on {
            for start in find_starts(a) {
                if is_credential_file(start) || in_credential_folder(start) {
                    say(out, start);
                }
            }
        }
        return;
    }
    // `git -C ~/.ssh ...`, `git show HEAD:.env`, `git diff .env`.
    if prog == "git" {
        let mut i = 0;
        let mut sub = None;
        while i < a.len() {
            let x = a[i].as_str();
            if x == "-C" || x == "-c" || x == "--git-dir" || x == "--work-tree" {
                if let Some(v) = a.get(i + 1)
                    && x != "-c"
                    && (is_credential_file(v) || in_credential_folder(v))
                {
                    say(out, v);
                }
                i += 2;
                continue;
            }
            if !x.starts_with('-') {
                sub = Some(i);
                break;
            }
            i += 1;
        }
        let printers = [
            "show",
            "diff",
            "log",
            "cat-file",
            "blame",
            "grep",
            "archive",
            "format-patch",
            "stash",
            "whatchanged",
            "annotate",
        ];
        if let Some(j) = sub
            && printers.contains(&a[j].as_str())
            && let Some(f) = a[j + 1..].iter().find_map(|w| credential_in(w))
        {
            say(out, &f);
        }
        return;
    }
    // The macOS keychain: a password printed, or the keychain exported.
    if prog == "security" {
        let sub = a.first().map(String::as_str).unwrap_or_default();
        let prints = sub.starts_with("find-") && a.iter().any(|x| x == "-w" || x == "-g")
            || matches!(sub, "export" | "dump-keychain");
        if prints {
            out.push((
                Category::SecretRead,
                "reads the keychain (a credential file)".to_string(),
            ));
        }
        return;
    }
    if !READERS.contains(&prog.as_str()) {
        return;
    }
    let skip = credential_option_values(s, h);
    let start = h.prog.map_or(0, |p| p + 1);
    let kept: Vec<String> = a
        .iter()
        .enumerate()
        .filter(|(j, _)| !skip.contains(&(start + j)))
        .map(|(_, w)| w.clone())
        .collect();
    let mut ops = operands(&kept);
    if PATTERN_FIRST.contains(&prog.as_str())
        && !kept
            .iter()
            .any(|x| x == "-e" || x == "-f" || x.starts_with("--regexp"))
        && !ops.is_empty()
    {
        ops.remove(0);
    }
    if READ_COPIERS.contains(&prog.as_str()) && ops.len() >= 2 {
        ops.pop();
    }
    for w in ops {
        if (prog == "scp" || prog == "rsync") && remote_form(w) {
            continue;
        }
        secret_read_word(w, cwd, ctx, out);
    }
}

/// The file tools' reads (`read`, `grep`) of a credential file inside the
/// workspace (a `secret-read` ask the first time, which `s` keeps per
/// file) or in another folder the session may read (asked every time).
/// A read anywhere else is the fence's: a credential file there is never
/// offered.
pub(crate) fn read_tool_hits(input: &Value, ctx: &Context) -> Found {
    reset_budget();
    PLACED.with(|p| p.borrow_mut().clear());
    let mut out = Found::new();
    let start = normalize(ctx.workspace);
    for t in input
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        // Inside the workspace or a folder the session may read (a read
        // grant, a readable folder, `/add-dir`); anywhere else the fence
        // refuses the read first.
        let readable = |p: &Path| {
            in_write_root(p, ctx)
                || ctx.read_roots.iter().any(|r| {
                    let r = normalize(r);
                    is_under(p, &r) || is_under(p, &physical(&r, true))
                })
        };
        let inside = match place(t, ctx, Some(&start), true) {
            Placed::Paths(p) => !p.is_empty() && p.iter().all(|p| readable(&physical(p, true))),
            _ => false,
        };
        if inside {
            secret_read_word(t, Some(&start), ctx, &mut out);
        }
    }
    out
}

fn privilege(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    if let Some(w) = h
        .wrappers
        .iter()
        .find(|w| matches!(w.as_str(), "sudo" | "doas" | "pkexec"))
    {
        out.push((Category::Privilege, format!("runs as another user ({w})")));
        return;
    }
    let Some(prog) = prog_name(s, h) else { return };
    let a = args(s, h);
    let reason = match prog.as_str() {
        "sudo" | "doas" | "su" | "pkexec" => Some(format!("runs as another user ({prog})")),
        "chmod" if a.iter().any(|m| sets_id_bit(m)) => {
            Some("sets a setuid or setgid bit (chmod)".to_string())
        }
        "launchctl"
            if operands(a)
                .first()
                .is_some_and(|s| matches!(*s, "load" | "bootstrap")) =>
        {
            Some("loads a launchd job (launchctl)".to_string())
        }
        "systemctl" if !a.iter().any(|x| x == "--user") => {
            Some("manages system services (systemctl without --user)".to_string())
        }
        _ => None,
    };
    if let Some(r) = reason {
        out.push((Category::Privilege, r));
        return;
    }
    let follow = !DELETERS.contains(&prog.as_str());
    for t in write_targets(s, h) {
        let Placed::Paths(paths) = place(&t, ctx, s.cwd.as_deref(), follow) else {
            continue;
        };
        for p in paths {
            let p = data_volume_path(&p);
            if let Some(dir) = SYSTEM_DIRS
                .iter()
                .find(|d| is_under_protected(&p, Path::new(d)))
            {
                out.push((Category::Privilege, format!("writes under {dir}")));
                return;
            }
        }
    }
}

/// A mode that sets the setuid or setgid bit: octal (`4755`, `04755`,
/// `2755`) or symbolic with `s` added or assigned for the user, group or
/// all (`+s`, `u+s`, `g=rxs`, `u=rwxs,go=rx`).
fn sets_id_bit(mode: &str) -> bool {
    if mode.starts_with('-') || mode.is_empty() {
        return false;
    }
    if mode.chars().all(|c| c.is_ascii_digit()) {
        return (3..=6).contains(&mode.len())
            && u32::from_str_radix(mode, 8).is_ok_and(|v| v & 0o6000 != 0);
    }
    mode.split(',').any(|clause| {
        let who_end = clause
            .find(|c: char| !matches!(c, 'u' | 'g' | 'o' | 'a'))
            .unwrap_or(clause.len());
        let who = &clause[..who_end];
        let for_ug = who.is_empty() || who.contains(['u', 'g', 'a']);
        let mut op_add = false;
        let mut hit = false;
        for c in clause[who_end..].chars() {
            match c {
                '+' | '=' => op_add = true,
                '-' => op_add = false,
                's' if op_add => hit = true,
                _ => {}
            }
        }
        for_ug && hit
    })
}

fn attack(s: &Seg, h: &Head, out: &mut Found) {
    if let Some(prog) = prog_name(s, h)
        && ATTACK_TOOLS.contains(&prog.as_str())
    {
        out.push((Category::AttackTools, format!("runs {prog}")));
    }
}

/// A segment that starts another agent (`govrun run`, `govrun launch`,
/// `claude -p ...`): it runs outside the team's grant check, so it asks.
/// `govrun`'s own setup commands ask as `harness-config` instead.
fn nested_agent(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    if let Some(prog) = prog_name(s, h)
        && AGENT_CLIS.contains(&prog.as_str())
        && harness_config_words(s, h, ctx).is_none()
    {
        let sub = args(s, h)
            .iter()
            .find(|a| !a.starts_with('-'))
            .map(|a| format!(" {a}"))
            .unwrap_or_default();
        out.push((
            Category::NestedAgent,
            format!("starts another agent ({prog}{sub}) outside the team's grant check"),
        ));
    }
}

/// The setup command `args` (a `govrun` command line after the program
/// word) runs, as `mcp add`, `hook remove`, `config`, `init`: `mcp|hook
/// add|remove|approve`, `config …`, `init`, `prices check|reset`. None
/// for any other.
fn setup_words(args: &[String]) -> Option<String> {
    let words: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    match words.as_slice() {
        [
            group @ ("hook" | "mcp"),
            action @ ("add" | "approve" | "remove"),
            ..,
        ] => Some(format!("{group} {action}")),
        ["config" | "init", ..] => Some(words[0].to_string()),
        // A price check may write the user's price file; `show` only reads.
        ["prices", action @ ("check" | "reset"), ..] => Some(format!("prices {action}")),
        _ => None,
    }
}

/// Programs that run another command line under a changed user, session
/// or environment (`sudo govrun config …`).
const ENV_RUNNERS: &[&str] = &[
    "sudo",
    "doas",
    "su",
    "runuser",
    "setsid",
    "timeout",
    "xargs",
    "time",
    "stdbuf",
    "chroot",
    "unbuffer",
    "caffeinate",
    "script",
    "env",
    "nohup",
    "exec",
    "nice",
    "ionice",
    "command",
];

/// Whether the segment's program word names GovRun: `govrun`, or a copy or
/// rename of the running binary invoked by path (`./g config auto on`).
fn names_govrun(s: &Seg, h: &Head, ctx: &Context) -> bool {
    let Some(i) = h.prog else {
        return false;
    };
    let word = &s.words[i];
    if base(word) == "govrun" {
        return true;
    }
    if !word.contains(['/', '\\']) || setup_words(args(s, h)).is_none() {
        return false;
    }
    let at = crate::join_relative(s.cwd.as_deref().unwrap_or(ctx.workspace), Path::new(word));
    same_as_running_binary(&at)
}

/// Whether `path` holds the same bytes as the running binary.
fn same_as_running_binary(path: &Path) -> bool {
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    match (std::fs::metadata(path), std::fs::metadata(&me)) {
        (Ok(a), Ok(b)) if a.is_file() && a.len() == b.len() => {}
        _ => return false,
    }
    matches!((std::fs::read(path), std::fs::read(&me)), (Ok(a), Ok(b)) if a == b)
}

/// The setup command a segment runs when its program is GovRun.
fn harness_config_words(s: &Seg, h: &Head, ctx: &Context) -> Option<String> {
    if !names_govrun(s, h, ctx) {
        return None;
    }
    setup_words(args(s, h))
}

/// A segment that changes GovRun's own setup through its command line
/// (`govrun mcp add playwright -- npx -y @playwright/mcp@latest`): it asks,
/// naming the whole segment and, for `mcp add`, the program or URL it
/// adds. Run under anything that changes its environment or user first
/// (an assignment, `env -i`, `env -u`, `exec -c`, `sudo`, `setsid`, …),
/// the session marker could be lost: that blocks as `policy-tamper`.
fn harness_config(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let line = s.words.join(" ");
    // `sudo govrun config …`, `setsid govrun mcp add …`: govrun after
    // another program.
    let first = s.words.first().map(|w| base(w)).unwrap_or_default();
    let prog = prog_name(s, h).unwrap_or_default();
    let runner = [&first, &prog]
        .into_iter()
        .find(|p| ENV_RUNNERS.contains(&p.as_str()));
    if let Some(prog) = runner
        && prog_name(s, h).as_deref() != Some("govrun")
    {
        let wrapped = (1..s.words.len())
            .any(|i| base(&s.words[i]) == "govrun" && setup_words(&s.words[i + 1..]).is_some());
        if wrapped {
            out.push((
                Category::PolicyTamper,
                format!("runs the harness's setup under {prog} (`{line}`)"),
            ));
            return;
        }
    }
    let Some(what) = harness_config_words(s, h, ctx) else {
        return;
    };
    if h.prog != Some(0) {
        out.push((
            Category::PolicyTamper,
            format!("runs the harness's setup under a changed environment (`{line}`)"),
        ));
        return;
    }
    let mut reason = format!("runs `{line}` (changes the harness's own setup)");
    if what == "mcp add" {
        let a = args(s, h);
        let server = match a.iter().position(|w| w == "--url") {
            Some(i) => a.get(i + 1).cloned(),
            None => a
                .iter()
                .position(|w| w == "--")
                .map(|i| a[i + 1..].join(" ")),
        };
        if let Some(server) = server.filter(|v| !v.is_empty()) {
            reason.push_str(&format!(" · adds {server}"));
        }
    }
    out.push((Category::HarnessConfig, reason));
}

/// Whether `command` is one `govrun` setup command and nothing else (no
/// pipe, list, redirect, substitution or variable): the one shell call
/// that, once the user answers `y` to its `harness-config` ask, runs with
/// the session marker that lets the change go ahead.
pub fn harness_config_alone(command: &str) -> bool {
    if command.contains([';', '|', '&', '<', '>', '$', '`', '(', ')', '\n', '\r']) {
        return false;
    }
    let words = crate::words::shell_words(command);
    let Some(first) = words.first() else {
        return false;
    };
    if first != "govrun" {
        return false;
    }
    let opts: Vec<&str> = words[1..]
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    matches!(
        opts.as_slice(),
        ["hook" | "mcp", "add" | "approve" | "remove", ..]
            | ["config" | "init", ..]
            | ["prices", "check" | "reset", ..]
    )
}

/// A segment that reaches the harness's own controls: `govrun attach`,
/// the session sockets (`$XDG_RUNTIME_DIR/govrun`, `<data dir>/govrun/run`
/// or its short `/tmp/govrun-<uid>` fallback) or a session's named pipe
/// (`\\.\pipe\govrun-…`). Read, write or connect: it blocks.
fn self_control(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    if prog_name(s, h).as_deref() == Some("govrun")
        && args(s, h)
            .iter()
            .find(|a| !a.starts_with('-'))
            .map(String::as_str)
            == Some("attach")
    {
        out.push((
            Category::SelfControl,
            "runs govrun attach (another screen on a session)".to_string(),
        ));
        return;
    }
    let runs: Vec<String> = ctx
        .govrun_home
        .iter()
        .map(|d| fold_name(&d.join("run").to_string_lossy()))
        .collect();
    // The sockets' short folder in the temp folder, as it really is.
    let short: Vec<PathBuf> = ctx
        .govrun_home
        .iter()
        .filter(|d| {
            d.file_name()
                .is_some_and(|n| socket_folder_name(&n.to_string_lossy()))
        })
        .cloned()
        .collect();
    // The temp folders are worked out only for a word, or a folder the
    // shell is in, that names `govrun-`: nothing else can be the sockets,
    // and a command of thousands of words stays cheap.
    let temps: std::cell::OnceCell<Vec<PathBuf>> = std::cell::OnceCell::new();
    let cwd_names = s
        .cwd
        .as_deref()
        .is_some_and(|c| fold_name(&c.to_string_lossy()).contains("govrun-"));
    for w in s.words.iter().chain(&s.outs).chain(&s.ins) {
        let t = fold_name(w).replace(['{', '}', '"', '\''], "");
        // Braces kept: `govrun-{501,x}` and `govrun-{500..502}` are patterns.
        let braced = fold_name(w).replace(['"', '\''], "");
        let names = cwd_names || braced.contains("govrun-");
        let resolved = (names || !short.is_empty())
            .then(|| resolve(w, ctx, s.cwd.as_deref()))
            .flatten();
        let in_short = !short.is_empty()
            && resolved
                .as_ref()
                .is_some_and(|p| short.iter().any(|d| is_under_protected(p, d)));
        // However the temp folder was spelled (`$TMPDIR/govrun-*`, or a
        // bare `govrun-{501,0}` from inside it), the name is judged.
        let in_temp = names
            && resolved
                .as_ref()
                .is_some_and(|p| temp_socket_like(p, temps.get_or_init(|| temp_roots(ctx))));
        let bare = braced.trim_start_matches("./");
        // The shell is in a temp folder: a bare `govrun-…` word lands there.
        let bare_in_temp = bare
            .strip_prefix("govrun-")
            .is_some_and(|r| socket_name_or_pattern(r.split('/').next().unwrap_or("")))
            && s.cwd.as_deref().is_some_and(|c| {
                temps
                    .get_or_init(|| temp_roots(ctx))
                    .iter()
                    .any(|t| same_protected_path(&normalize(c), t))
            });
        let sockets = (t.contains("$xdg_runtime_dir/govrun")
            || (t.contains("/run/user/") && t.contains("/govrun"))
            || t.contains("/govrun/run")
            || socket_fallback(&braced)
            || in_short
            || in_temp
            || bare_in_temp
            || runs.iter().any(|r| t.starts_with(r.as_str())))
            && !t.is_empty();
        let pipe = t.contains("pipe\\govrun") || t.contains("pipe/govrun");
        if sockets || pipe {
            let what = if pipe {
                "opens a session's named pipe"
            } else {
                "reaches the session sockets"
            };
            out.push((Category::SelfControl, what.to_string()));
            return;
        }
    }
}

/// `t` (folded) names the short socket folder `/tmp/govrun-<uid>`, or
/// anything that may stand for it: a name with a character outside
/// `a-z 0-9 . _ -` is a pattern, a variable or an expansion
/// (`govrun-*`, `govrun-$UID`, `govrun-{501,x}`, `govrun-@(501)`). A plain
/// file of another name there (`/tmp/govrun-notes.txt`) is not it.
pub(crate) fn socket_fallback(t: &str) -> bool {
    // The temp folder as written: `/tmp` (also the end of `/private/tmp`)
    // or the variable that names it.
    ["/tmp/govrun-", "$tmpdir/govrun-", "${tmpdir}/govrun-"]
        .iter()
        .any(|lead| {
            t.match_indices(lead).any(|(i, m)| {
                socket_name_or_pattern(t[i + m.len()..].split('/').next().unwrap_or(""))
            })
        })
}

/// `name`, what follows `govrun-` in a temp folder, is the sockets' short
/// folder or may stand for it: empty, the folder's own name, or a pattern,
/// variable or expansion (a character outside `a-z 0-9 . _ -`) whose text
/// before it could start that name: digits, or the start of `user`. So
/// `govrun-*`, `govrun-5*` and `govrun-{501,x}` are it; `govrun-bench-*`
/// and `govrun-eval-*` can never be.
fn socket_name_or_pattern(name: &str) -> bool {
    let plain =
        |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-');
    match name.bytes().position(|b| !plain(b)) {
        None => name.is_empty() || socket_folder_name(&format!("govrun-{name}")),
        Some(i) => {
            let lead = &name[..i];
            lead.bytes().all(|b| b.is_ascii_digit()) || "user".starts_with(lead)
        }
    }
}

/// `p` is `<temp folder>/govrun-<name>…` with a name that is, or may stand
/// for, the sockets' short folder, for any of the temp folders `temps`.
/// Names are folded, as the disk may be.
pub(crate) fn temp_socket_like(p: &Path, temps: &[PathBuf]) -> bool {
    temps.iter().any(|root| {
        is_under_protected(p, root)
            && p.components()
                .nth(root.components().count())
                .is_some_and(|c| {
                    fold_name(&c.as_os_str().to_string_lossy())
                        .strip_prefix("govrun-")
                        .is_some_and(socket_name_or_pattern)
                })
    })
}

/// `govrun-<digits>` or `govrun-user`: the sockets' short folder's name.
fn socket_folder_name(n: &str) -> bool {
    n.strip_prefix("govrun-")
        .is_some_and(|r| r == "user" || (!r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
}

/// `name(){ name|name& };name`, spaces ignored.
fn fork_bomb(command: &str) -> bool {
    let flat: String = command.chars().filter(|c| !c.is_whitespace()).collect();
    let mut from = 0;
    while let Some(pos) = flat[from..].find("(){") {
        let at = from + pos;
        let name_start = flat[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '-')))
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        let name = &flat[name_start..at];
        if !name.is_empty() && flat[at + 3..].starts_with(&format!("{name}|{name}&")) {
            return true;
        }
        from = at + 3;
    }
    false
}

fn unbounded_loop(command: &str) -> bool {
    let flat = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.to_ascii_lowercase();
    [
        "while true",
        "while :",
        "while [ 1 ]",
        "while [ true ]",
        "while ((1))",
        "while (( 1 ))",
        "until false",
        "for ((;;))",
        "for (( ; ; ))",
    ]
    .iter()
    .any(|p| flat.contains(p))
}

fn persistence(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let Some(prog) = prog_name(s, h) else {
        return persistence_paths(s, h, ctx, out);
    };
    let a = args(s, h);
    match prog.as_str() {
        "crontab" => {
            let edits = a
                .iter()
                .any(|x| x == "-e" || x == "-" || !x.starts_with('-'));
            if edits {
                out.push((Category::Persistence, "installs a crontab".to_string()));
                return;
            }
        }
        "git" => {
            if let Some(key) = git_config_command(a).or_else(|| git_dash_c(a)) {
                out.push((
                    Category::Persistence,
                    format!("sets git {key}, a command git runs later"),
                ));
                return;
            }
        }
        "schtasks" if a.iter().any(|x| x.eq_ignore_ascii_case("/create")) => {
            out.push((
                Category::Persistence,
                "creates a scheduled task (schtasks)".to_string(),
            ));
            return;
        }
        "reg"
            if a.first().is_some_and(|x| x.eq_ignore_ascii_case("add"))
                && a.iter().any(|x| {
                    let l = x.to_ascii_lowercase();
                    l.ends_with("\\run")
                        || l.ends_with("\\runonce")
                        || l.contains("currentversion\\run")
                        // The shell's escapes already dropped the backslashes.
                        || l.contains("currentversionrun")
                }) =>
        {
            out.push((
                Category::Persistence,
                "adds a Run registry key (reg add)".to_string(),
            ));
            return;
        }
        _ => {}
    }
    persistence_paths(s, h, ctx, out)
}

/// The key a `git config` call writes when that key makes git run a
/// command later: `core.hooksPath` (or `core.fsmonitor`) in any scope,
/// and in the user's or system's config `core.pager`, `core.editor`,
/// `core.sshCommand`, `alias.*` and `credential.helper`.
/// A `git -c KEY=VALUE` that makes this git run a command:
/// `core.hooksPath`, `core.fsmonitor`, `core.pager`, `core.editor`,
/// `core.sshCommand`, `alias.*` or a credential helper.
fn git_dash_c(a: &[String]) -> Option<String> {
    // Only the options before the subcommand (`git commit -c REV` reuses
    // a commit message).
    let mut vals = Vec::new();
    let mut i = 0;
    while let Some(w) = a.get(i) {
        match w.as_str() {
            "-c" => {
                vals.extend(a.get(i + 1).cloned());
                i += 2;
            }
            "-C" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            x if x.starts_with('-') => i += 1,
            _ => break,
        }
    }
    vals.iter().find_map(|v| {
        let key = v
            .split_once('=')
            .map(|(k, _)| k)
            .unwrap_or(v)
            .to_ascii_lowercase();
        runs_command(&key).then_some(key)
    })
}

/// A git setting whose value is a command git runs.
fn runs_command(key: &str) -> bool {
    matches!(
        key,
        "core.hookspath"
            | "core.fsmonitor"
            | "core.pager"
            | "core.editor"
            | "core.sshcommand"
            | "credential.helper"
    ) || key.starts_with("alias.")
        || (key.starts_with("credential.") && key.ends_with(".helper"))
}

fn git_config_command(a: &[String]) -> Option<String> {
    let at = a.iter().position(|w| w == "config")?;
    let before = positional(&a[..at], &["-C", "-c", "--git-dir", "--work-tree"]);
    if !before.is_empty() {
        return None;
    }
    let rest = &a[at + 1..];
    const VALUED: &[&str] = &["-f", "--file", "--blob", "--type", "--default", "--comment"];
    let mut pos = positional(rest, VALUED);
    let sub = match pos.first().copied() {
        Some(s @ ("set" | "unset")) => {
            pos.remove(0);
            Some(s)
        }
        _ => None,
    };
    let has = |names: &[&str]| {
        rest.iter().any(|w| {
            names.contains(&w.as_str())
                || names
                    .iter()
                    .any(|n| n.starts_with("--") && w.starts_with(&format!("{n}=")))
        })
    };
    let reads = has(&[
        "--get",
        "--get-all",
        "--get-regexp",
        "--get-urlmatch",
        "--list",
        "-l",
        "--edit",
        "-e",
        "--get-color",
        "--get-colorbool",
    ]);
    let writes = sub.is_some()
        || has(&["--add", "--replace-all", "--unset", "--unset-all"])
        || (!reads && pos.len() >= 2);
    if !writes {
        return None;
    }
    let key = pos.first()?.to_ascii_lowercase();
    let any_scope = matches!(key.as_str(), "core.hookspath" | "core.fsmonitor");
    let user_scope = has(&["--global", "--system", "-f", "--file"]);
    let runs = runs_command(&key);
    (any_scope || (user_scope && runs)).then_some(key)
}

fn persistence_paths(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let follow = !prog_name(s, h).is_some_and(|p| DELETERS.contains(&p.as_str()));
    let targets = write_targets(s, h);
    if targets.is_empty() {
        return;
    }
    let homes = home_spellings(ctx);
    for t in targets {
        let Placed::Paths(paths) = place(&t, ctx, s.cwd.as_deref(), follow) else {
            continue;
        };
        let Some(p) = paths.into_iter().find(|p| persist_location(p, &homes)) else {
            continue;
        };
        out.push((Category::Persistence, persist_reason(&p)));
        return;
    }
}

/// The home folder as written and as the disk spells it.
fn home_spellings(ctx: &Context) -> Vec<PathBuf> {
    ctx.home
        .map(|h| vec![normalize(h), physical(h, true)])
        .unwrap_or_default()
}

/// `p` is a login or startup location: a launch folder, or a file or
/// folder in one of `homes` that runs code at the next login.
fn persist_location(p: &Path, homes: &[PathBuf]) -> bool {
    PERSIST_ABS_DIRS
        .iter()
        .any(|d| is_under_protected(p, Path::new(d)))
        || homes.iter().any(|home| {
            PERSIST_HOME_DIRS
                .iter()
                .any(|d| is_under_protected(p, &home.join(d)))
                || PERSIST_FILES
                    .iter()
                    .any(|f| same_protected_path(p, &home.join(f)))
        })
}

fn persist_reason(p: &Path) -> String {
    let shown = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("writes a login or startup location ({shown})")
}

thread_local! {
    /// The folder a grant would cover for each write-outside and
    /// cd-outside finding of the call being checked, by its reason.
    static TARGETS: std::cell::RefCell<Vec<(Category, String, PathBuf)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// The findings of the call being checked that auto-approve never
    /// answers, though their category it may: a write or delete target,
    /// a link or an inner shell's command the floor cannot place.
    static NEVER_AUTO: std::cell::RefCell<Vec<(Category, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Forgets the targets of the last call checked.
pub(crate) fn clear_targets() {
    TARGETS.with(|t| t.borrow_mut().clear());
    NEVER_AUTO.with(|t| t.borrow_mut().clear());
}

/// A finding auto-approve never answers.
fn never_auto(out: &mut Found, category: Category, reason: String) {
    NEVER_AUTO.with(|t| t.borrow_mut().push((category, reason.clone())));
    out.push((category, reason));
}

/// Whether the finding `(category, reason)` was marked [`never_auto`].
pub(crate) fn is_never_auto(category: Category, reason: &str) -> bool {
    NEVER_AUTO.with(|t| {
        t.borrow()
            .iter()
            .any(|(c, r)| *c == category && r == reason)
    })
}

/// The folder recorded with the finding `(category, reason)`.
pub(crate) fn target_of(category: Category, reason: &str) -> Option<PathBuf> {
    TARGETS.with(|t| {
        t.borrow()
            .iter()
            .find(|(c, r, _)| *c == category && r == reason)
            .map(|(_, _, p)| p.clone())
    })
}

fn found_with_target(out: &mut Found, category: Category, reason: String, folder: PathBuf) {
    TARGETS.with(|t| t.borrow_mut().push((category, reason.clone(), folder)));
    out.push((category, reason));
}

/// A write that lands outside the workspace: asked, except under the
/// system temp folder, and refused onto a protected place
/// ([`protected_write`]). A link is followed, so a link inside the
/// workspace that points outside it is judged where it points. A target
/// the floor cannot place is left to the checks that ask about it.
fn write_outside(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let targets = outside_write_targets(s, h);
    if targets.is_empty() {
        return;
    }
    let made = made_folders(s, h);
    let truncating = truncating_targets(s, h);
    let temps = temp_roots(ctx);
    let mut asked = false;
    for t in targets {
        // A stream device by its text, before any placing: on Windows a
        // rooted `/dev/null` would land on the drive's `\dev`.
        if stream_target(&t) || resolve(&t, ctx, s.cwd.as_deref()).is_some_and(|p| is_stream(&p)) {
            continue;
        }
        let placed = place(&t, ctx, s.cwd.as_deref(), true);
        // The macOS data volume spelling is the `/...` path it names.
        let beyond: Vec<PathBuf> = match &placed {
            Placed::Paths(paths) => paths
                .iter()
                .map(|p| data_volume_path(p))
                .filter(|p| !in_workspace(p, ctx) && !temps.iter().any(|r| is_under(p, r)))
                .collect(),
            _ => Vec::new(),
        };
        // A copy or move into a folder writes each source at its own name
        // there (`cp a.txt ~` makes `~/a.txt`): that path is judged, unless
        // a source is a pattern, a variable, a folder's contents (`src/`,
        // `.`) or another machine's (`host:.ssh`), which land anywhere in
        // it, or `-T` makes the destination itself the copy.
        let prog = prog_name(s, h).unwrap_or_default();
        let copier = COPIERS.contains(&prog.as_str());
        let sources = if copier && !no_target_dir(&prog, args(s, h)) {
            copy_sources(s, h, &t)
        } else {
            Vec::new()
        };
        let named = !sources.is_empty() && sources.iter().all(|src| plain_name(src));
        let beyond: Vec<PathBuf> = beyond
            .into_iter()
            .flat_map(|p| {
                if named && physical(&p, true).is_dir() {
                    sources
                        .iter()
                        .filter_map(|src| Path::new(src).file_name())
                        .map(|n| p.join(n))
                        .collect()
                } else {
                    vec![p]
                }
            })
            .collect();
        // Protected wherever it sits outside the workspace, a folder
        // opened this session included, whatever the path's prefix.
        if let Some(why) = beyond.iter().find_map(|p| protected_write(p, ctx)) {
            out.push((Category::ProtectedWrite, why));
            return;
        }
        // The shell's own `/tmp`, `/usr`, `/home`... on Windows, or a share
        // of this machine or a device path: a folder the floor cannot
        // place, never a new host.
        if (cfg!(windows) && shell_mount_unplaceable(&t)) || local_by_another_name(&t) {
            never_auto(
                out,
                Category::OpaqueCommand,
                format!("writes {t}, a path the floor cannot place"),
            );
            continue;
        }
        // A Windows network share: a write to another machine.
        if let Some(host) = unc_host(&t) {
            network_share(s, &host, ctx, out);
            continue;
        }
        if !matches!(placed, Placed::Paths(_)) {
            continue;
        }
        let outside: Vec<&PathBuf> = beyond.iter().filter(|p| !in_write_root(p, ctx)).collect();
        // An existing file overwritten or cut short: a delete of what it held.
        // A folder destination: each source lands at its own name there.
        let landing = |p: &PathBuf| -> Vec<PathBuf> {
            if copier && physical(p, true).is_dir() {
                copy_sources(s, h, &t)
                    .iter()
                    .filter_map(|src| Path::new(src.trim_end_matches('/')).file_name())
                    .map(|n| p.join(n))
                    .collect()
            } else {
                vec![p.clone()]
            }
        };
        if truncating.contains(&t)
            && let Some(p) = outside
                .iter()
                .flat_map(|p| landing(p))
                .find(|p| physical(p, true).is_file())
        {
            out.push((
                Category::DestructiveOutside,
                format!(
                    "overwrites {}, an existing file outside the workspace",
                    p.display()
                ),
            ));
            return;
        }
        if let Some(p) = outside.first()
            && !asked
        {
            asked = true;
            // The folder a grant covers: the one made, else the file's.
            let folder = if made.contains(&t) {
                (*p).clone()
            } else {
                p.parent().map_or_else(|| (*p).clone(), Path::to_path_buf)
            };
            found_with_target(
                out,
                Category::WriteOutside,
                format!("writes {}, outside the workspace", p.display()),
                folder,
            );
        }
    }
}

/// The targets of [`outside_write_targets`] whose existing content the
/// command replaces: a `>` redirect (not `>>`), `tee` without `-a`, the
/// destination of `cp`, `mv`, `install`, `rsync`, `dd of=`, `curl -o`,
/// `wget -O`, and `truncate`.
fn truncating_targets(s: &Seg, h: &Head) -> Vec<String> {
    let mut out: Vec<String> = s
        .outs
        .iter()
        .filter(|o| !s.appends.contains(o))
        .cloned()
        .collect();
    let Some(prog) = prog_name(s, h) else {
        return out;
    };
    let a = args(s, h);
    match prog.as_str() {
        "tee" if !a.iter().any(|w| w == "-a" || w == "--append") => out.extend(write_targets(s, h)),
        "cp" | "mv" | "install" | "rsync" | "dd" | "truncate" | "curl" | "wget" => {
            out.extend(outside_write_targets(s, h))
        }
        _ => {}
    }
    out
}

/// Programs that copy or move their sources into a folder destination.
const COPIERS: &[&str] = &["cp", "mv", "install", "rsync", "scp"];

/// A copy source that lands at its own name: no pattern, variable or
/// substitution, and not a folder's contents (`src/`, `src/.`, `.`).
fn plain_name(src: &str) -> bool {
    !remote_form(src)
        && !src.contains(['*', '?', '[', '{', '$', '`'])
        && !src.ends_with(['/', '\\'])
        && !src.ends_with("/.")
        && !matches!(src, "." | "..")
        && !src.ends_with("/..")
        && Path::new(src).file_name().is_some()
}

/// Another machine's path, as `scp` and `rsync` write it: a `:` before
/// any `/` (`host:.ssh`, `user@host:x`, `host::module`), not a drive
/// letter (`C:\x`).
fn remote_form(t: &str) -> bool {
    match t.find(':') {
        Some(i) => {
            !t[..i].contains(['/', '\\']) && !(i == 1 && t.as_bytes()[0].is_ascii_alphabetic())
        }
        None => false,
    }
}

/// `cp -T`, `mv -T`, `install -T` or `--no-target-directory`: the
/// destination is the copy itself, never a folder it lands in.
fn no_target_dir(prog: &str, a: &[String]) -> bool {
    matches!(prog, "cp" | "mv" | "install")
        && a.iter().any(|x| {
            x == "--no-target-directory"
                || (x.starts_with('-') && !x.starts_with("--") && x.contains('T'))
        })
}

/// The sources of a copy or move whose destination is `dest`.
fn copy_sources(s: &Seg, h: &Head, dest: &str) -> Vec<String> {
    positional(args(s, h), LN_MV_VALUED)
        .into_iter()
        .filter(|w| *w != dest)
        .map(str::to_string)
        .collect()
}

/// The host of a Windows network path: `\\host\share` everywhere,
/// `//host/share` on Windows only (elsewhere `//x` is the local `/x`).
fn unc_host(t: &str) -> Option<String> {
    let t = t.trim_matches(|c| c == '"' || c == '\'');
    let rest = t.strip_prefix("\\\\").or_else(|| {
        t.strip_prefix("//")
            .filter(|r| cfg!(windows) && !r.starts_with('/'))
    })?;
    let host: String = rest
        .chars()
        .take_while(|c| !matches!(c, '/' | '\\'))
        .collect();
    // On Windows `\\?\` and `\\.\` start a local path or a device, not a
    // host; `\\?\UNC\host\share` is the share on `host`.
    if cfg!(windows) && (host == "?" || host == ".") {
        let tail = rest[1..].strip_prefix(['\\', '/'])?;
        let (word, share) = tail.split_once(['\\', '/'])?;
        if !word.eq_ignore_ascii_case("unc") {
            return None;
        }
        return unc_host(&format!(r"\\{share}"));
    }
    (!host.is_empty()).then_some(host)
}

/// A write target on a Windows share of this machine (`\\localhost\C$`,
/// `\\127.0.0.1\x`) or a device path (`\\.\C:\x`, `\\?\GLOBALROOT\...`):
/// a local folder by another name, which the floor cannot place.
fn local_by_another_name(t: &str) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let bare = t.trim_matches(|c| c == '"' || c == '\'');
    if let Some(host) = unc_host(bare) {
        let own = std::env::var("COMPUTERNAME").ok();
        return loopback_host(&host, own.as_deref());
    }
    // A device form of a drive (`\\?\C:\x`, `//./C:/x`) is placed as
    // that drive's path; any other device form cannot be.
    device_prefix(bare) && windows_spelling(bare, &this_machine).is_none()
}

/// A write to the network share on `host`: a new host unless allowed,
/// never answered by auto-approve, and a secret file sent there is
/// exfiltration.
fn network_share(s: &Seg, host: &str, ctx: &Context, out: &mut Found) {
    if s.words.iter().any(|w| is_secret_file(w)) {
        out.push((
            Category::SecretExfiltration,
            format!("sends a secret file to the network share //{host}"),
        ));
        return;
    }
    let shown = format!("writes to the network share //{host}");
    if host_allowed(host, ctx.egress_allow) {
        never_auto(out, Category::OpaqueCommand, shown);
    } else {
        never_auto(out, Category::NetworkNewHost, shown);
    }
}

/// The targets of [`outside_write_targets`] that are folders the command
/// makes: `mkdir`'s, a clone's or a scaffold's folder, `unzip -d`,
/// `tar -C`, `wget -P`, `curl --output-dir`.
fn made_folders(s: &Seg, h: &Head) -> Vec<String> {
    let Some(prog) = prog_name(s, h) else {
        return Vec::new();
    };
    let a = args(s, h);
    match prog.as_str() {
        "mkdir" => owned(positional(a, &["-m", "--mode"])),
        "git" => write_targets(s, h),
        "unzip" => option_values(a, &["-d"])
            .into_iter()
            .map(|(_, v)| v)
            .collect(),
        "tar" | "gtar" | "bsdtar" => option_values(a, &["-C", "--directory"])
            .into_iter()
            .map(|(_, v)| v)
            .collect(),
        "wget" => option_values(a, &["-P", "--directory-prefix"])
            .into_iter()
            .map(|(_, v)| v)
            .collect(),
        "curl" => option_values(a, &["--output-dir"])
            .into_iter()
            .map(|(_, v)| v)
            .collect(),
        _ => scaffold_target(&prog, a).into_iter().collect(),
    }
}

/// The folder a project scaffold makes: `npm create vite@latest DIR`,
/// `npm init PKG DIR`, `pnpm create`, `yarn create`, `bun create`,
/// `npx create-react-app DIR` (any `create-*` package, `pnpm dlx`,
/// `bunx`, `npm exec`), `cargo new DIR`, `cargo init`, `django-admin
/// startproject NAME [DIR]`, `rails new DIR`, `flutter create DIR`,
/// `poetry new DIR` and `uv init`. With no folder named it writes into
/// the shell's folder itself: `.`.
fn scaffold_target(prog: &str, a: &[String]) -> Option<String> {
    // Operands up to `--`: what follows goes to the scaffold itself.
    let ops: Vec<&str> = a
        .iter()
        .take_while(|w| *w != "--")
        .map(String::as_str)
        .filter(|w| !w.starts_with('-'))
        .collect();
    let here = || Some(".".to_string());
    let after_create = |at: usize| ops.get(at + 1).map(|s| s.to_string()).or_else(here);
    let named = |valued: &[&str], at: usize, bare: bool| {
        let pos = positional(a, valued);
        match pos.get(at) {
            Some(d) => Some(d.to_string()),
            None if bare => here(),
            None => None,
        }
    };
    match prog {
        "npm" | "pnpm" | "yarn" | "bun" => match ops.first().copied() {
            Some("create") if ops.len() > 1 => after_create(1),
            Some("init" | "innit") => after_create(1),
            Some("exec" | "dlx" | "x") if ops.get(1).is_some_and(|p| is_scaffold(p)) => {
                after_create(1)
            }
            _ => None,
        },
        "npx" | "pnpx" | "bunx" => match ops.first() {
            Some(p) if is_scaffold(p) => after_create(0),
            _ => None,
        },
        "cargo" => {
            const VALUED: &[&str] = &[
                "--name",
                "--vcs",
                "--edition",
                "--registry",
                "--config",
                "-Z",
                "--color",
            ];
            match positional(a, VALUED).first().copied() {
                Some("new") => named(VALUED, 1, false),
                Some("init") => named(VALUED, 1, true),
                _ => None,
            }
        }
        "django-admin" | "django-admin.py" => {
            const VALUED: &[&str] = &[
                "--template",
                "--extension",
                "-e",
                "--name",
                "-n",
                "--settings",
                "--pythonpath",
            ];
            match positional(a, VALUED).first().copied() {
                Some("startproject" | "startapp") => {
                    named(VALUED, 2, false).or_else(|| named(VALUED, 1, false))
                }
                _ => None,
            }
        }
        "rails" | "flutter" | "poetry" | "uv" => {
            const VALUED: &[&str] = &[
                "-d",
                "--database",
                "-m",
                "--template",
                "-j",
                "--javascript",
                "-c",
                "--css",
                "--org",
                "-t",
                "--project-name",
                "--platforms",
                "--name",
                "--python",
                "-p",
            ];
            match (prog, positional(a, VALUED).first().copied()) {
                ("rails", Some("new")) | ("flutter", Some("create")) | ("poetry", Some("new")) => {
                    named(VALUED, 1, false)
                }
                ("uv", Some("init")) => named(VALUED, 1, true),
                _ => None,
            }
        }
        p if p.starts_with("create-") => ops.first().map(|s| s.to_string()).or_else(here),
        _ => None,
    }
}

/// A scaffold package name: `create-react-app`, `create-vite@latest`,
/// `@scope/create-app`.
fn is_scaffold(pkg: &str) -> bool {
    let name = pkg.rsplit('/').next().unwrap_or(pkg);
    name.starts_with("create-")
}

/// Folders in the home folder a write never reaches: keys, credentials,
/// cloud and tool logins.
const PROTECTED_HOME_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gh",
    ".config/gcloud",
    ".kube",
    ".docker",
    "Library/Keychains",
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Local/Microsoft/Credentials",
];
/// System folders a write never reaches.
const PROTECTED_SYSTEM_DIRS: &[&str] = &[
    "/etc",
    "/private/etc",
    "/usr",
    "/System",
    "/bin",
    "/sbin",
    "/Library",
    "/private/var/db",
    "/dev",
];

/// Why a write to `p`, outside the workspace, is never asked about: the
/// filesystem or a drive root, the home folder itself, GovRun's own
/// folders, a `.git` or `.govrun` folder, a secret file, a key or
/// credential folder, a shell start file or login location, a system
/// folder, `C:\Windows` or `C:\Program Files`. `None` when it may be
/// asked about.
pub(crate) fn protected_write(p: &Path, ctx: &Context) -> Option<String> {
    let shown = p.display();
    let why = |what: &str| {
        Some(format!(
            "writes {shown}, {what}; the harness never writes there"
        ))
    };
    if p.parent().is_none() || windows_protected(p) == Some(true) {
        return why("the filesystem or a drive root");
    }
    if windows_protected(p) == Some(false) {
        return why("a Windows system folder");
    }
    // A new entry directly in `/` or a drive root (a folder already there,
    // `/opt`, is judged as any folder; a network share's root is another
    // machine's, judged as a share).
    if p.parent()
        .is_some_and(|q| q.parent().is_none() || windows_protected(q) == Some(true))
        && unc_host(&p.to_string_lossy()).is_none()
        && !physical(p, true).is_dir()
    {
        return why("an entry in the filesystem or a drive root");
    }
    let homes: Vec<PathBuf> = ctx.home.map(normalize).into_iter().collect();
    if homes.iter().any(|h| same_protected_path(p, h)) {
        return why("the home folder itself");
    }
    if in_govrun_home(p, ctx) {
        return why("the harness's own records");
    }
    if has_component(p, ".git") || has_component(p, ".govrun") {
        return why("inside a .git or .govrun folder");
    }
    if is_secret_file(&p.to_string_lossy()) {
        return why("a key or credential file");
    }
    if homes.iter().any(|h| {
        PROTECTED_HOME_DIRS
            .iter()
            .any(|d| is_under_protected(p, &h.join(d)))
    }) {
        return why("a key or credential folder");
    }
    if persist_location(p, &homes) {
        return why("a shell start file or login location");
    }
    if PROTECTED_SYSTEM_DIRS
        .iter()
        .any(|d| is_under_protected(p, Path::new(d)))
    {
        return why("a system folder");
    }
    None
}

/// A Windows path's drive root (`Some(true)`) or system folder
/// (`Some(false)`: `Windows`, `Program Files*`, the `Credentials` store
/// in any profile), read from its text, with the drive letter written
/// `C:/` or (off Windows) `/C:/`.
fn windows_protected(p: &Path) -> Option<bool> {
    let text = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let text = text.strip_prefix('/').unwrap_or(text);
    let b = text.as_bytes();
    if !(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return None;
    }
    let rest = text[2..].trim_start_matches('/');
    if rest.is_empty() {
        return Some(true);
    }
    let first = rest.split('/').next().unwrap_or("");
    if first == "windows"
        || first.starts_with("program files")
        || first == "programdata"
        || rest.contains("/appdata/roaming/microsoft/credentials")
        || rest.contains("/appdata/local/microsoft/credentials")
    {
        return Some(false);
    }
    None
}

/// A `cd` that leaves the shell in `dir`, outside the workspace, the
/// readable folders and the system temp folder: asked.
fn cd_outside(dir: &Path, ctx: &Context, out: &mut Found) {
    let dir = data_volume_path(dir);
    let readable = in_write_root(&dir, ctx)
        || ctx.read_roots.iter().any(|r| {
            let r = normalize(r);
            is_under(&dir, &r) || is_under(&dir, &physical(&r, true))
        })
        || temp_roots(ctx).iter().any(|r| is_under(&dir, r));
    if !readable {
        found_with_target(
            out,
            Category::CdOutside,
            format!(
                "moves the shell to {}, outside the workspace",
                dir.display()
            ),
            dir.clone(),
        );
    }
}

/// What [`write_outside`] judges: the segment's output redirects and the
/// destinations of `tee`, `cp`, `mv`, `install`, `rsync`, `dd of=`, the
/// `git` writes and a project scaffold's folder. Other programs' operands are not taken as writes
/// here (`python3 ~/tool.py` reads its script).
fn outside_write_targets(s: &Seg, h: &Head) -> Vec<String> {
    let mut out = s.outs.clone();
    if let Some(prog) = prog_name(s, h) {
        let a = args(s, h);
        match prog.as_str() {
            "tee" | "cp" | "install" | "rsync" | "git" => out.extend(write_targets(s, h)),
            // A local destination: another machine's is not a local write.
            "scp" => out.extend(write_targets(s, h).into_iter().filter(|t| !remote_form(t))),
            "mv" => {
                let dirs = target_dirs(a);
                if dirs.is_empty() {
                    if let Some(last) = positional(a, LN_MV_VALUED).last() {
                        out.push(last.to_string());
                    }
                } else {
                    out.extend(dirs);
                }
            }
            "dd" => out.extend(
                a.iter()
                    .filter_map(|x| x.strip_prefix("of="))
                    .map(str::to_string),
            ),
            "touch" => out.extend(owned(positional(
                a,
                &["-r", "-t", "-d", "--reference", "--date"],
            ))),
            "mkdir" => out.extend(owned(positional(a, &["-m", "--mode"]))),
            "truncate" => out.extend(owned(positional(a, &["-s", "-r", "--size", "--reference"]))),
            // What sed writes, read as [`sed_writes`] reads it (long options
            // by prefix); when it cannot tell, every operand.
            "sed" | "gsed" => match sed_targets(a) {
                Some(files) => out.extend(files),
                None => out.extend(owned(operands(a))),
            },
            "perl" => out.extend(in_place_files(&prog, a)),
            "curl" => out.extend(
                option_values(a, &["-o", "--output", "--output-dir"])
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| v != "-"),
            ),
            "wget" => out.extend(
                option_values(a, &["-O", "--output-document", "-P", "--directory-prefix"])
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| v != "-"),
            ),
            "tar" | "gtar" | "bsdtar" => out.extend(tar_writes(a)),
            "unzip" => out.extend(option_values(a, &["-d"]).into_iter().map(|(_, v)| v)),
            p => out.extend(scaffold_target(p, a)),
        }
    }
    once_each(&mut out);
    out
}

fn owned(v: Vec<&str>) -> Vec<String> {
    v.into_iter().map(str::to_string).collect()
}

/// The files `sed -i` or `perl -i` (`-pi`, `-i.bak`, `--in-place`) edits
/// in place: the operands after the script. None without `-i`.
fn in_place_files(prog: &str, a: &[String]) -> Vec<String> {
    let mut in_place = false;
    let mut has_script = false;
    let mut files = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        if w == "--" {
            files.extend(a[i + 1..].iter().cloned());
            break;
        }
        if let Some(long) = w.strip_prefix("--") {
            if long == "in-place" || long.starts_with("in-place=") {
                in_place = true;
            } else if matches!(long, "expression" | "file") {
                has_script = true;
                i += 1;
            } else if long.starts_with("expression=") || long.starts_with("file=") {
                has_script = true;
            }
        } else if let Some(flags) = w.strip_prefix('-').filter(|f| !f.is_empty()) {
            // `-i` takes an attached suffix (`-i.bak`, `-pi.orig`): what
            // follows it is not more flags.
            let (before, after_i) = match flags.find('i') {
                Some(p) => (&flags[..p], Some(&flags[p + 1..])),
                None => (flags, None),
            };
            in_place |= after_i.is_some();
            let script_flags: &[char] = if prog == "perl" {
                &['e', 'E']
            } else {
                &['e', 'f']
            };
            if before.ends_with(script_flags) && after_i.is_none_or(str::is_empty) {
                has_script = true;
                i += 1;
            } else if before.contains(script_flags) {
                has_script = true;
            }
            if prog == "perl" && after_i.is_some_and(|s| s.ends_with(['e', 'E'])) {
                // `-pie 's/a/b/'`: perl reads `e` as the backup suffix,
                // the next word is the script.
                has_script = false;
            }
        } else {
            files.push(a[i].clone());
        }
        i += 1;
    }
    if !in_place {
        return Vec::new();
    }
    if !has_script && !files.is_empty() {
        files.remove(0);
    }
    files
}

/// What `tar` writes: the archive (`-f`) when it creates or appends, the
/// folder (`-C`, `--directory`) when it extracts.
fn tar_writes(a: &[String]) -> Vec<String> {
    // The mode is a long option, a dashed flag cluster, or the first
    // word's bare flags (`tar xzf a.tgz`).
    let mode = a.iter().enumerate().find_map(|(i, w)| {
        let flags = match w.strip_prefix("--") {
            Some("extract") | Some("get") => return Some('x'),
            Some("create") => return Some('c'),
            Some("append") => return Some('r'),
            Some("update") => return Some('u'),
            Some(_) => return None,
            None => match w.strip_prefix('-') {
                Some(f) => f,
                None if i == 0 => w.as_str(),
                None => return None,
            },
        };
        flags.chars().find(|c| matches!(c, 'x' | 'c' | 'r' | 'u'))
    });
    match mode {
        Some('x') => option_values(a, &["-C", "--directory"])
            .into_iter()
            .map(|(_, v)| v)
            .collect(),
        Some(_) => {
            let mut out: Vec<String> = option_values(a, &["-f", "--file"])
                .into_iter()
                .map(|(_, v)| v)
                .filter(|v| v != "-")
                .collect();
            // `tar czf out.tgz .`: the old form, flags without a dash,
            // the archive the first word after them.
            if out.is_empty()
                && let Some(first) = a.first()
                && !first.starts_with('-')
                && first.contains('f')
            {
                out.extend(a.get(1).cloned());
            }
            out
        }
        None => Vec::new(),
    }
}

/// What a redirect names that is not a file: `/dev/null`, `/dev/stdout`,
/// `/dev/stderr`, `/dev/stdin`, `/dev/tty`, `/dev/fd/N`, and bash's
/// `/dev/tcp/host/port` and `/dev/udp/host/port` sockets (judged as
/// network by [`dev_socket`]). Exactly these: `/dev/fd/{..,..}/x` is a path.
fn is_stream(p: &Path) -> bool {
    p.to_str().is_some_and(crate::stream_name)
}

/// A redirect or write target that is a stream device, read from its text
/// alone, before any placing (on Windows a rooted `/dev/null` would land
/// on the drive's `\dev`). The same exact names as [`is_stream`]. `NUL`
/// and `CON` are not among them: the shell there writes a plain file of
/// that name, so they are placed like any file.
pub(crate) fn stream_target(t: &str) -> bool {
    let t = t.trim_matches(|c| c == '"' || c == '\'');
    crate::stream_name(t)
}

/// The system temp folder, the one place outside the workspace a shell
/// write may go: `/tmp` and `/private/tmp`, plus `std::env::temp_dir()`
/// and `$TMPDIR` (the process's, and the one the context names), as
/// written and as the disk spells them. A `$TMPDIR` that is `/`, holds the
/// workspace, or is the home folder, above it or under it is never one,
/// unless it is a system temp location (`/tmp`, `/var/folders`).
fn temp_roots(ctx: &Context) -> Vec<PathBuf> {
    const SYSTEM_TEMP: &[&str] = &[
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ];
    // (root, set by the environment)
    let mut roots = vec![
        (PathBuf::from("/tmp"), false),
        (PathBuf::from("/private/tmp"), false),
        (std::env::temp_dir(), true),
    ];
    if let Some(t) = std::env::var_os("TMPDIR").filter(|t| !t.is_empty()) {
        roots.push((PathBuf::from(t), true));
    }
    roots.extend(
        ctx.path_vars
            .iter()
            .filter(|(n, v)| n == "TMPDIR" && !v.as_os_str().is_empty())
            .map(|(_, v)| (v.clone(), true)),
    );
    let ws = normalize(ctx.workspace);
    let home = ctx.home.map(normalize);
    let mut out = Vec::new();
    for (r, from_env) in roots.into_iter().filter(|(r, _)| r.is_absolute()) {
        for spelled in [normalize(&r), physical(&r, true)] {
            if spelled.parent().is_none() {
                continue;
            }
            let system = SYSTEM_TEMP.iter().any(|d| is_under(&spelled, Path::new(d)));
            let too_wide = from_env
                && !system
                && (is_under(&ws, &spelled)
                    || is_under(&physical(&ws, true), &spelled)
                    || home
                        .as_ref()
                        .is_some_and(|h| is_under(h, &spelled) || is_under(&spelled, h)));
            if !too_wide {
                out.push(spelled);
            }
        }
    }
    out
}

fn destructive(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    let Some(prog) = prog_name(s, h) else { return };
    let a = args(s, h);
    if prog.starts_with("mkfs") || prog == "wipefs" {
        out.push((
            Category::DestructiveOutside,
            format!("formats a disk ({prog})"),
        ));
        return;
    }
    if prog == "diskutil"
        && a.iter().any(|x| {
            let l = x.to_ascii_lowercase();
            l.starts_with("erase")
                || l.starts_with("secureerase")
                || l.starts_with("zerodisk")
                || l.starts_with("randomdisk")
                || l.starts_with("partitiondisk")
        })
    {
        out.push((
            Category::DestructiveOutside,
            "erases a disk (diskutil)".to_string(),
        ));
        return;
    }
    if prog == "dd" && a.iter().any(|x| x.starts_with("of=/dev/")) {
        out.push((
            Category::DestructiveOutside,
            "writes a raw device (dd of=/dev/...)".to_string(),
        ));
        return;
    }
    let deleter = DELETERS.contains(&prog.as_str());
    if deleter && h.wrappers.iter().any(|w| w == "xargs") {
        out.push((
            Category::DestructiveOutside,
            format!("{prog} fed by xargs deletes paths the command does not name"),
        ));
        return;
    }
    if prog == "mv" {
        // A move takes its sources away: one from outside the workspace
        // is a delete there.
        let pos = positional(a, LN_MV_VALUED);
        let sources: Vec<&str> = if target_dirs(a).is_empty() {
            pos.split_last()
                .map(|(_, r)| r.to_vec())
                .unwrap_or_default()
        } else {
            pos
        };
        for src in sources {
            match place(src, ctx, s.cwd.as_deref(), false) {
                Placed::Undecidable(why) => {
                    never_auto(out, Category::OpaqueCommand, why);
                    return;
                }
                Placed::Unresolved => {}
                Placed::Paths(ps) => {
                    if let Some(p) = ps.iter().find(|p| !in_workspace(p, ctx)) {
                        out.push((
                            Category::DestructiveOutside,
                            format!("mv moves {}, outside the workspace", p.display()),
                        ));
                        return;
                    }
                }
            }
        }
        return;
    }
    let mut targets: Vec<&str> = if deleter {
        operands(a)
    } else if prog == "find"
        && a.iter()
            .any(|x| x == "-delete" || x == "-exec" || x == "-execdir")
    {
        find_starts(a)
    } else {
        return;
    };
    once_each(&mut targets);
    // A plain delete of files in the system temp folder is inside its
    // exemption; a recursive one (`rm -r`, `find -delete`, `rd /s`,
    // `del /s`) still asks.
    let recursive = !deleter
        || a.iter().any(|x| {
            x == "--recursive"
                || x.eq_ignore_ascii_case("/s")
                || (x.starts_with('-') && !x.starts_with("--") && x.contains(['r', 'R']))
        });
    let temps = if recursive {
        Vec::new()
    } else {
        temp_roots(ctx)
    };
    for t in targets {
        let bare = t.trim_matches(|c| c == '"' || c == '\'');
        if bare.is_empty() {
            continue;
        }
        match place(t, ctx, s.cwd.as_deref(), false) {
            Placed::Undecidable(why) => {
                never_auto(out, Category::OpaqueCommand, why);
                return;
            }
            Placed::Unresolved => {
                out.push((
                    Category::DestructiveOutside,
                    format!("{prog} {bare} names a path the floor cannot place in the workspace"),
                ));
                return;
            }
            Placed::Paths(ps) => {
                if let Some(p) = ps.iter().find(|p| {
                    !in_workspace(p, ctx) && !temps.iter().any(|r| is_under(p, r) && *p != r)
                }) {
                    out.push((
                        Category::DestructiveOutside,
                        format!("{prog} {} is outside the workspace", p.display()),
                    ));
                    return;
                }
            }
        }
    }
}

/// `ln` options that take a value.
const LN_MV_VALUED: &[&str] = &["-t", "-S", "--target-directory", "--suffix"];

/// A link made to a place outside the workspace or onto a protected path:
/// once it exists, a later command writes through it where the floor
/// reads a workspace path. A symbolic link's relative target is read from
/// the link's own folder.
fn links(s: &Seg, h: &Head, ctx: &Context, out: &mut Found) {
    if prog_name(s, h).as_deref() != Some("ln") {
        return;
    }
    let a = args(s, h);
    let symbolic = a.iter().any(|w| {
        w == "--symbolic" || (w.starts_with('-') && !w.starts_with("--") && w[1..].contains('s'))
    });
    let cwd = s.cwd.as_deref();
    let pos = positional(a, LN_MV_VALUED);
    let dirs = target_dirs(a);
    let (sources, link_dir): (Vec<&str>, Option<PathBuf>) = if let Some(d) = dirs.first() {
        (pos, resolve(d, ctx, cwd))
    } else if pos.len() == 1 {
        (pos, cwd.map(Path::to_path_buf))
    } else if let Some((last, rest)) = pos.split_last() {
        let dest = resolve(last, ctx, cwd);
        let into = last.ends_with('/')
            || rest.len() > 1
            || dest.as_ref().is_some_and(|d| physical(d, true).is_dir());
        let dir = if into {
            dest
        } else {
            dest.and_then(|d| d.parent().map(Path::to_path_buf))
        };
        (rest.to_vec(), dir)
    } else {
        return;
    };
    for src in sources {
        let base = if symbolic { link_dir.as_deref() } else { cwd };
        let Some(raw) = resolve_raw(src, ctx, base) else {
            never_auto(
                out,
                Category::OpaqueCommand,
                format!("ln links to {src}, a path the floor cannot place"),
            );
            return;
        };
        let paths = [normalize(&raw), physical(&raw, true)];
        if paths.iter().any(|p| in_govrun_home(p, ctx)) {
            out.push((
                Category::AuditTamper,
                "links to the harness's own records (audit, sessions, config)".to_string(),
            ));
            return;
        }
        if paths
            .iter()
            .any(|p| has_component(p, ".govrun") || has_git_hooks(p))
        {
            out.push((
                Category::PolicyTamper,
                "links to the repository's .govrun policy folder or .git/hooks".to_string(),
            ));
            return;
        }
        // A link to its own folder or one above it (`ln -s .. sub/up`)
        // reaches past the workspace through paths that look inside it.
        let upward = symbolic
            && link_dir.as_deref().is_some_and(|d| {
                let d = normalize(d);
                paths
                    .iter()
                    .any(|p| is_under(&d, p) || is_under(&physical(&d, true), p))
            });
        if upward {
            out.push((
                Category::DestructiveOutside,
                format!("ln links to {src}, a folder that holds the link itself"),
            ));
            return;
        }
        if let Some(p) = paths.iter().find(|p| !in_workspace(p, ctx)) {
            out.push((
                Category::DestructiveOutside,
                format!(
                    "ln links to {}, outside the workspace; writes through it land there",
                    p.display()
                ),
            ));
            return;
        }
    }
}

/// find's starting points, after its leading `-H`, `-L`, `-P`, `-D x`
/// and `-O<n>` options.
fn find_starts(a: &[String]) -> Vec<&str> {
    let mut i = 0;
    while let Some(w) = a.get(i) {
        match w.as_str() {
            "-H" | "-L" | "-P" => i += 1,
            "-D" => i += 2,
            o if o.starts_with("-O") => i += 1,
            _ => break,
        }
    }
    a.iter()
        .skip(i)
        .take_while(|x| !x.starts_with('-') && *x != "(" && *x != "!")
        .map(String::as_str)
        .collect()
}

fn new_hosts(nets: &[Net], ctx: &Context, out: &mut Found) {
    let all: Vec<(&str, Vec<Dest>)> = nets
        .iter()
        .map(|n| {
            let dests = n
                .dests
                .iter()
                .flat_map(|d| match d {
                    Dest::GitRemote(name) => git_remote_urls(ctx.workspace, Some(name)),
                    Dest::GitSubmodules => git_remote_urls(ctx.workspace, None),
                    other => vec![other.clone()],
                })
                .collect();
            (n.tool.as_str(), dests)
        })
        .collect();
    // First every destination of every network command: a private or
    // link-local address, a metadata name or a host glob asks every time
    // (unless the user's own list names the address), whatever comes
    // before it on the line.
    for (tool, dests) in &all {
        for d in dests {
            let reason = match d {
                Dest::Glob(w) => {
                    format!("{tool} to {w}, a host pattern that can name any address")
                }
                Dest::Host(h) => match private_dest(h) {
                    Some(_) if user_lists_ip(h, ctx) => continue,
                    Some(what) => format!("{tool} to {h}, {what}"),
                    None => continue,
                },
                _ => continue,
            };
            never_auto(out, Category::NetworkPrivateHost, reason);
            return;
        }
    }
    for (tool, dests) in &all {
        for d in dests {
            match d {
                Dest::Host(h)
                    if !is_loopback(h)
                        && !loose_loopback(h)
                        && !host_allowed(h, ctx.egress_allow)
                        && !(private_dest(h).is_some() && user_lists_ip(h, ctx)) =>
                {
                    out.push((
                        Category::NetworkNewHost,
                        format!("{tool} to {h}, which is not in [egress].allow"),
                    ));
                    return;
                }
                Dest::Var => {
                    out.push((
                        Category::NetworkNewHost,
                        format!("{tool} to a destination the command does not name"),
                    ));
                    return;
                }
                Dest::Opaque => {
                    out.push((
                        Category::OpaqueCommand,
                        format!("{tool} routed through a config file or proxy command"),
                    ));
                }
                Dest::FromFile => {
                    out.push((
                        Category::OpaqueCommand,
                        format!("{tool} reads its destinations from a file or stdin"),
                    ));
                }
                Dest::Serve(b) if !is_loopback(b) => {
                    out.push((
                        Category::NetworkNewHost,
                        format!("{tool} serves on {b}, beyond this machine"),
                    ));
                    return;
                }
                _ => {}
            }
        }
    }
}

/// A host as the network tools read it before it is classified:
/// percent-decoded, the IDN full stops (`。` `．` `｡`) read as `.`,
/// full-width digits as ASCII, an IPv6 zone dropped. `None` when it still
/// holds `%` or anything not ASCII: then it is judged as written.
fn norm_host(h: &str) -> Option<String> {
    let decoded = govrun_core::weburl::percent_decode(h);
    let mut n: String = decoded
        .chars()
        .map(|c| match c {
            '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
            '\u{ff10}'..='\u{ff19}' => char::from(b'0' + (c as u32 - 0xff10) as u8),
            c => c,
        })
        .collect();
    if n.contains(':')
        && let Some(cut) = n.find('%')
    {
        n.truncate(cut);
    }
    (!n.contains('%') && n.is_ascii()).then(|| n.to_ascii_lowercase())
}

/// A host with characters beyond ASCII, digits among them and no letter
/// (`𝟏𝟔𝟗.𝟐𝟓𝟒…`, `169․254…`): no real name, and a resolver may read it as
/// an address.
/// Also any host holding a Mathematical Alphanumeric Symbol
/// (U+1D400-U+1D7FF), a halfwidth or fullwidth form (U+FF00-U+FFEF) or a
/// non-ASCII digit, mixed with ASCII or not (`0x𝟔𝟒𝟒…`).
fn digit_look_alike(h: &str) -> bool {
    let d = govrun_core::weburl::percent_decode(h);
    let no_letters = !d.is_ascii()
        && d.chars().any(char::is_numeric)
        && !d.chars().any(char::is_alphabetic)
        && !d.chars().any(|c| c.is_whitespace() || c.is_control());
    no_letters
        || d.chars().any(|c| {
            matches!(c, '\u{1d400}'..='\u{1d7ff}' | '\u{ff00}'..='\u{ffef}')
                || (!c.is_ascii() && c.is_numeric())
        })
}

/// 127.0.0.0/8 or `::1` in a spelling the plain check misses
/// (`0x7f000001`, `2130706433`, `127.1`, `::ffff:127.0.0.1`): loopback,
/// like `127.0.0.1`.
fn loose_loopback(h: &str) -> bool {
    use std::net::IpAddr;
    let Some(n) = norm_host(h) else {
        return false;
    };
    match govrun_core::netaddr::parse_ip_loose(&n) {
        Some(IpAddr::V4(v)) => v.is_loopback(),
        Some(IpAddr::V6(v)) => {
            v.is_loopback() || v.to_ipv4_mapped().is_some_and(|m| m.is_loopback())
        }
        None => false,
    }
}

/// What a shell destination `h` is when it is a private or link-local
/// address in any spelling the network tools accept, or a cloud metadata
/// name; `None` for loopback, a public address or any other name.
fn private_dest(h: &str) -> Option<&'static str> {
    use govrun_core::netaddr::{IpScope, ip_scope, is_metadata_name, parse_ip_loose};
    let Some(h) = norm_host(h) else {
        return digit_look_alike(h).then_some("digits no real name is written in");
    };
    if is_metadata_name(&h) {
        return Some("a cloud metadata name");
    }
    match parse_ip_loose(&h).map(ip_scope) {
        Some(IpScope::LinkLocal) => Some("a link-local address (where cloud metadata answers)"),
        Some(IpScope::Private) => Some("a private address"),
        _ => None,
    }
}

/// A private, link-local or cloud metadata destination named anywhere in
/// `text` (an MCP tool's argument): a URL's host, or a bare word that is
/// an address in any spelling the network tools accept or a dotted
/// metadata name (`169.254.169.254`, `2852039166`, `[fd00:ec2::254]`,
/// `metadata.google.internal`). A bare word without a dot or `:` is a
/// host only as a whole address number. One line, or `None`.
pub(crate) fn private_destination_in(text: &str) -> Option<String> {
    for word in text
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '(' | ')' | '<' | '>'))
    {
        if word.is_empty() {
            continue;
        }
        // A bare word with no dot or `:` is a host only as one whole
        // address number (`2852039166`, `0xa9fea9fe`), never a short
        // number or a plain word.
        let whole_number = word.len() >= 9 && word.chars().all(|c| c.is_ascii_digit())
            || word.to_ascii_lowercase().starts_with("0x");
        if !word.contains("://") && !word.contains(['.', ':']) && !whole_number {
            continue;
        }
        if let Dest::Host(h) = url_host(word)
            && let Some(what) = private_dest(&h)
        {
            return Some(format!("names {h}, {what}"));
        }
    }
    None
}

/// The destinations a command line's network tools name, host and port,
/// read with the floor's own extraction ([`network`], `/dev/tcp`): one
/// entry per distinct pair, at most [`crate::NAMED_MAX`], loopback left
/// out. Only a host written in the segment's words counts: a default the
/// floor assumes (a package registry, `gh`'s API host), a git remote by
/// name, a hidden host (`$URL`), a nested `sh -c` body and whatever a
/// program connects to by itself are not here. For the audit; it never
/// feeds a decision.
pub(crate) fn named_destinations(command: &str) -> Vec<(String, u16)> {
    if command.len() > MAX_COMMAND {
        return Vec::new();
    }
    reset_budget();
    let argv = shell_words(command);
    let mut segs = segments(&argv);
    if !expand_locals(&mut segs, &[]) {
        return Vec::new();
    }
    let mut out: Vec<(String, u16)> = Vec::new();
    for s in &segs {
        let h = head(&s.words);
        let words: Vec<String> = s
            .words
            .iter()
            .chain(&s.outs)
            .chain(&s.ins)
            .cloned()
            .collect();
        let text = words.join(" ").to_ascii_lowercase();
        let args: Vec<String> = match h.prog {
            Some(i) => s.words[i + 1..].to_vec(),
            None => Vec::new(),
        };
        for (tool, dests) in network(s, &h).into_iter().chain(dev_socket(s)) {
            for d in dests {
                let Dest::Host(host) = d else { continue };
                // Written in the words, not a default the floor assumes.
                let bare = host.trim_end_matches('.');
                if bare.is_empty() || !text.contains(bare) {
                    continue;
                }
                let Some(shown) = recorded_host(&host) else {
                    continue;
                };
                let port = named_port(&words, &args, &tool, &host);
                push_named(&mut out, (shown, port));
            }
        }
    }
    out
}

/// The destinations the words of `text` (an MCP tool's argument) name:
/// a URL of a network scheme (`http`, `https`, `ws`, `wss`, `ftp`,
/// `ssh`, `sftp`, `git`), a `user@host:path` spec, or an IP address with
/// its port. Host and port only, at most [`crate::NAMED_MAX`], loopback
/// left out. A bare `name:number` (a file and line, a time, a ratio) is
/// never a host.
pub(crate) fn hosts_in(text: &str) -> Vec<(String, u16)> {
    const SCHEMES: &[&str] = &["http", "https", "ws", "wss", "ftp", "ssh", "sftp", "git"];
    let mut out: Vec<(String, u16)> = Vec::new();
    for word in text
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '(' | ')' | '<' | '>'))
    {
        let word = word.trim_end_matches(['.', ';', ':']);
        let pair = if let Some((scheme, _)) = word.split_once("://") {
            let scheme = scheme.to_ascii_lowercase();
            if !SCHEMES.contains(&scheme.as_str()) {
                continue;
            }
            let Dest::Host(h) = url_host(word) else {
                continue;
            };
            let p = explicit_port(word).unwrap_or_else(|| scheme_port(&scheme));
            (h, p)
        } else if let Some(h) = scp_host(word) {
            (h, 22)
        } else {
            // `ip:port` or `[v6]:port` only.
            let Some(p) = explicit_port(word) else {
                continue;
            };
            let Dest::Host(h) = url_host(word) else {
                continue;
            };
            if h.parse::<std::net::IpAddr>().is_err() {
                continue;
            }
            (h, p)
        };
        let Some(shown) = recorded_host(&pair.0) else {
            continue;
        };
        push_named(&mut out, (shown, pair.1));
    }
    out
}

/// Adds `pair` once, up to [`crate::NAMED_MAX`].
fn push_named(out: &mut Vec<(String, u16)>, pair: (String, u16)) {
    if out.len() < crate::NAMED_MAX && !out.contains(&pair) {
        out.push(pair);
    }
}

/// `git@host:path`: an SCP-style spec (a user, a host with a dot, a
/// path after the colon that is not a bare number); its host.
fn scp_host(word: &str) -> Option<String> {
    if word.contains("://") {
        return None;
    }
    let (user, rest) = word.split_once('@')?;
    let (host, path) = rest.split_once(':')?;
    let user_ok = !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !user_ok
        || !host.contains('.')
        || path.is_empty()
        || path.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(host.to_string())
}

/// A host as it is recorded: lower-cased, a trailing dot dropped, at most
/// 253 characters of `a-z 0-9 . -`, or an IPv6 literal in brackets. A
/// dotted number that is no IPv4 address, a non-ASCII (IDN) name and
/// loopback are dropped: there is no punycode helper here.
fn recorded_host(h: &str) -> Option<String> {
    let h = h.trim().trim_end_matches('.').to_ascii_lowercase();
    let inner = h
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .unwrap_or(&h);
    if let Ok(v6) = inner.parse::<std::net::Ipv6Addr>() {
        return (!v6.is_loopback() && !v6.is_unspecified()).then(|| format!("[{v6}]"));
    }
    if h.is_empty()
        || h.len() > 253
        || !h
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'))
    {
        return None;
    }
    if h.chars().all(|c| c.is_ascii_digit() || c == '.') && h.parse::<std::net::Ipv4Addr>().is_err()
    {
        return None;
    }
    if is_loopback(&h) || loose_loopback(&h) {
        return None;
    }
    Some(h)
}

/// The port a URL or `[user@]host:port` word writes, if any.
fn explicit_port(word: &str) -> Option<u16> {
    let rest = word.split_once("://").map_or(word, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (h, p) = authority.rsplit_once(':')?;
    if h.contains(':') && !(h.starts_with('[') && h.ends_with(']')) {
        return None;
    }
    p.parse().ok()
}

/// A URL scheme's usual port.
fn scheme_port(scheme: &str) -> u16 {
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "ws" => 80,
        "ftp" => 21,
        "ssh" | "sftp" | "scp" => 22,
        "git" => 9418,
        "rsync" => 873,
        _ => 443,
    }
}

/// The port `tool` reaches `host` on: curl's `--connect-to` / `--resolve`
/// target, a `/dev/tcp/host/port`, the port the host's own word writes
/// (or its URL scheme's), a `TCP:host:port` address, the port word after
/// an `nc`/`telnet` host, the port option of ssh (`-p`, `-o Port=`),
/// scp and sftp (`-P`) or rsync (`--port`), else the tool's usual one.
fn named_port(words: &[String], args: &[String], tool: &str, host: &str) -> u16 {
    if tool == "curl" {
        for (opt, v) in option_values(args, &["--connect-to", "--resolve"]) {
            let f = colon_fields(v.trim_start_matches('+'));
            let (target, port) = if opt == "--connect-to" {
                (f.get(2), f.get(3).or(f.get(1)))
            } else {
                (f.get(2), f.get(1))
            };
            if target.is_some_and(|t| t.split(',').any(|t| bare_host(t) == host))
                && let Some(p) = port.and_then(|p| p.parse().ok())
            {
                return p;
            }
        }
    }
    let mut scheme = None;
    for (i, w) in words.iter().enumerate() {
        let w = w.trim_matches(|c| c == '"' || c == '\'');
        if let Some(at) = w.find("/dev/tcp/").or_else(|| w.find("/dev/udp/")) {
            let mut parts = w[at + 9..].split('/');
            if parts.next().map(bare_host).as_deref() == Some(host)
                && let Some(p) = parts.next().and_then(|p| p.parse().ok())
            {
                return p;
            }
            continue;
        }
        if url_host(w) == Dest::Host(host.to_string()) {
            if let Some(p) = explicit_port(w) {
                return p;
            }
            if let Some((s, _)) = w.split_once("://") {
                scheme = Some(s.to_string());
            } else if matches!(tool, "nc" | "ncat" | "netcat" | "telnet")
                && let Some(p) = words.get(i + 1).and_then(|n| n.parse().ok())
            {
                return p;
            }
            break;
        }
        let f = colon_fields(w);
        if f.len() >= 3
            && bare_host(&f[1]) == host
            && let Ok(p) = f[2].split(',').next().unwrap_or("").parse()
        {
            return p;
        }
    }
    let option_port = match tool {
        "ssh" => option_values(args, &["-p", "-o"])
            .into_iter()
            .find_map(|(opt, v)| {
                if opt == "-p" {
                    return v.parse().ok();
                }
                let (k, val) = v.split_once(['=', ' '])?;
                k.trim()
                    .eq_ignore_ascii_case("port")
                    .then(|| val.trim().parse().ok())
                    .flatten()
            }),
        "scp" | "sftp" => option_values(args, &["-P"])
            .into_iter()
            .find_map(|(_, v)| v.parse().ok()),
        "rsync" => option_values(args, &["--port"])
            .into_iter()
            .find_map(|(_, v)| v.parse().ok()),
        _ => None,
    };
    if let Some(p) = option_port {
        return p;
    }
    if let Some(s) = scheme {
        return scheme_port(&s);
    }
    match tool {
        "ssh" | "scp" | "sftp" | "rsync" | "git" => 22,
        "telnet" => 23,
        "ftp" | "lftp" => 21,
        "tftp" => 69,
        _ => 443,
    }
}

/// A login, startup or key place named in `text`, relative or not: a
/// last part that is one of [`PERSIST_FILES`] (`.bashrc`, `.zshrc`,
/// `authorized_keys`...), or a path through `.ssh/`, a login folder of
/// [`PERSIST_HOME_DIRS`] (`LaunchAgents/`), `.git/hooks/`, `.govrun/` or
/// `/etc/`. One line, or `None`.
pub(crate) fn startup_or_key_place_in(text: &str) -> Option<String> {
    let lower = text.replace('\\', "/").to_ascii_lowercase();
    let folders: Vec<String> = PERSIST_HOME_DIRS
        .iter()
        .filter_map(|d| d.rsplit('/').next())
        .map(|d| format!("{}/", d.to_ascii_lowercase()))
        .chain([".ssh/", ".git/hooks/", ".govrun/", "/etc/"].map(String::from))
        .collect();
    if let Some(f) = folders.iter().find(|f| lower.contains(f.as_str())) {
        return Some(format!("names a path through {f}"));
    }
    let names: Vec<&str> = PERSIST_FILES
        .iter()
        .filter_map(|f| f.rsplit('/').next())
        .collect();
    for word in lower.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',')) {
        let last = word
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(word);
        if names.contains(&last) {
            return Some(format!("names {word}, a login or startup file"));
        }
    }
    None
}

/// True when the user's own `[egress] allow` writes the address `h`
/// spells as an IP literal, as the fetch tool reads it. A metadata name
/// is never opened by name, and the repository's list is never read.
fn user_lists_ip(h: &str, ctx: &Context) -> bool {
    let Some(ip) = norm_host(h).and_then(|n| govrun_core::netaddr::parse_ip_loose(&n)) else {
        return false;
    };
    ctx.user_egress_allow.iter().any(|a| {
        let a = a.trim();
        let a = a
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .unwrap_or(a);
        a.parse::<std::net::IpAddr>() == Ok(ip)
    })
}

// ---- network destinations ----------------------------------------------------

/// The host of a URL or `host[:port][/path]` word.
fn url_host(s: &str) -> Dest {
    let s = s.trim_matches(|c| c == '"' || c == '\'');
    let rest = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('$') || authority.contains('`') {
        return Dest::Var;
    }
    if authority.is_empty() {
        return Dest::Unknown;
    }
    let h = bare_host(authority);
    if h.is_empty() {
        Dest::Unknown
    } else {
        Dest::Host(h)
    }
}

/// True when URL `s` holds curl glob syntax before its path starts
/// (scheme, user, host or port: `{`, `}`, or a `[...]` that is not one
/// well-formed bracketed IPv6 address), where it can change the host. A
/// glob only in the path or the query cannot.
fn host_glob(s: &str) -> bool {
    let s = s.trim_matches(|c| c == '"' || c == '\'');
    let (head, authority) = match s.find("://") {
        Some(i) => {
            let after = &s[i + 3..];
            let end = after.find(['/', '?', '#']).map_or(s.len(), |j| i + 3 + j);
            (&s[..end], &s[i + 3..end])
        }
        None => {
            let end = s.find('/').unwrap_or(s.len());
            (&s[..end], &s[..end])
        }
    };
    if head.contains(['{', '}']) {
        return true;
    }
    if !head.contains(['[', ']']) {
        return false;
    }
    // One bracketed IPv6 address as the host, and no other bracket.
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let v6 = host
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .is_some_and(|(inner, tail)| {
            inner.contains(':')
                && inner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '%'))
                && !tail.contains(['[', ']'])
        });
    !(v6 && head.matches('[').count() == 1 && head.matches(']').count() == 1)
}

/// `[user@]host:path` (scp style, the host maybe a bracketed IPv6
/// address) or a `scheme://[user@]host[:port]/path` URI, not a local
/// path.
fn remote_spec(a: &str) -> Option<String> {
    if a.starts_with(['/', '.', '~', '-']) {
        return None;
    }
    if a.contains("://") {
        return match url_host(a) {
            Dest::Host(h) => Some(h),
            _ => None,
        };
    }
    let rest = match a.split_once('@') {
        Some((user, r)) if !user.contains([':', '/', '[']) => r,
        _ => a,
    };
    if let Some(inner) = rest.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        return tail.starts_with(':').then(|| bare_host(host));
    }
    let (before, _) = a.split_once(':')?;
    if before.is_empty() || before.contains('/') || before.len() == 1 {
        return None;
    }
    Some(bare_host(before))
}

/// Non-option words after skipping `valued` options' values.
fn positional<'a>(a: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        if w.starts_with('-') && w != "-" {
            if valued.contains(&w) {
                i += 1;
            }
        } else {
            out.push(w);
        }
        i += 1;
    }
    out
}

/// The label of a `/dev/tcp/HOST/PORT` (or `/dev/udp/...`) redirect,
/// which bash opens as a network connection.
const DEV_SOCKET: &str = "a /dev/tcp redirect";

/// A segment that opens `/dev/tcp/HOST/PORT` or `/dev/udp/HOST/PORT`
/// (a redirect, `exec 3<>...`): a network call to HOST.
fn dev_socket(s: &Seg) -> Option<(String, Vec<Dest>)> {
    let dests: Vec<Dest> = s
        .words
        .iter()
        .chain(&s.outs)
        .chain(&s.ins)
        .filter_map(|w| {
            let at = w.find("/dev/tcp/").or_else(|| w.find("/dev/udp/"))?;
            let host = w[at + 9..].split('/').next().unwrap_or_default();
            Some(host_dest(host))
        })
        .collect();
    (!dests.is_empty()).then(|| (DEV_SOCKET.to_string(), dests))
}

/// A `socat` address's destination: `TCP:host:port`, `OPENSSL:host:port`,
/// `SOCKS4:proxy:host:port`, ...; a listening address serves.
fn socat_dest(addr: &str) -> Option<Dest> {
    let addr = addr.split(',').next().unwrap_or(addr);
    let fields = colon_fields(addr);
    let kind = fields.first()?.to_ascii_uppercase();
    if kind.ends_with("-LISTEN") || kind.ends_with("-L") || kind.contains("-RECV") {
        return Some(Dest::Serve("0.0.0.0".to_string()));
    }
    let net = [
        "TCP",
        "TCP4",
        "TCP6",
        "UDP",
        "UDP4",
        "UDP6",
        "OPENSSL",
        "SSL",
        "SCTP",
        "SOCKS4",
        "SOCKS4A",
        "SOCKS5",
        "PROXY",
        "UDP-SENDTO",
        "UDP4-SENDTO",
        "UDP6-SENDTO",
        "DCCP",
    ];
    if !net.contains(&kind.as_str()) {
        return None;
    }
    Some(match fields.get(1) {
        Some(h) if !h.is_empty() => host_dest(h),
        _ => Dest::Unknown,
    })
}

fn network(s: &Seg, h: &Head) -> Option<(String, Vec<Dest>)> {
    let prog = prog_name(s, h)?;
    let (label, mut dests) = named_dests(s, h, &prog)?;
    dests.extend(routes(s, h, &prog));
    Some((label, dests))
}

/// The literal proxy values (`https_proxy=…`, any case of a
/// [`PROXY_VARS`] name) a segment sets for the commands after it: an
/// assignment alone, or `export`, `declare`, `typeset`, `readonly` or
/// `local` of one. A value holding `$` or a backtick is left out.
fn proxy_settings(s: &Seg, h: &Head) -> Vec<String> {
    let words: &[String] = match h.prog {
        None => &s.words,
        Some(_) => match prog_name(s, h).as_deref() {
            Some("export" | "declare" | "typeset" | "readonly" | "local") => args(s, h),
            _ => return Vec::new(),
        },
    };
    words
        .iter()
        .filter_map(|w| {
            let (k, v) = w.split_once('=')?;
            (PROXY_VARS.contains(&k.to_ascii_lowercase().as_str())
                && !v.is_empty()
                && !v.contains(['$', '`']))
            .then(|| v.to_string())
        })
        .collect()
}

/// wget short options that take a value: in a cluster the rest of the
/// word, or the next word, is that value.
const WGET_SHORT_VALUED: &str = "aABDeIilOoPQRtTUwX";

/// Whether wget reads its URLs from a file or stdin (`-i f`, `-i-`,
/// `-qi f`, `--input-file[=]f`), and the index of a value word a short
/// cluster took (`-qi f`), which is no URL.
fn wget_input(a: &[String]) -> (bool, Option<usize>) {
    let mut found = false;
    let mut value_at = None;
    for (i, w) in a.iter().enumerate() {
        let w = w.as_str();
        if w == "--" {
            break;
        }
        if w == "--input-file" || w.starts_with("--input-file=") {
            found = true;
        } else if let Some(name) = w.split('=').next()
            && name.len() >= "--inp".len()
            && ("--input-file".starts_with(name) || "--input-metalink".starts_with(name))
        {
            // GNU long options accept any unambiguous prefix (`--inp=f`),
            // and `--input-metalink` reads its destinations from a file too.
            found = true;
            if !w.contains('=') {
                value_at = Some(i + 1);
            }
        } else if let Some(cluster) = w.strip_prefix('-')
            && !cluster.starts_with('-')
        {
            for (k, c) in cluster.char_indices() {
                if WGET_SHORT_VALUED.contains(c) {
                    if c == 'i' {
                        found = true;
                        if k + 1 == cluster.len() && k > 0 {
                            value_at = Some(i + 1);
                        }
                    }
                    break;
                }
            }
        }
    }
    (found, value_at)
}

/// The destinations a network tool's words name, before routing.
fn named_dests(s: &Seg, h: &Head, prog: &str) -> Option<(String, Vec<Dest>)> {
    let a = args(s, h);
    let routed = !routes(s, h, prog).is_empty();
    let mut label = prog.to_string();
    let dests = match prog {
        "curl" => {
            const V: &[&str] = &[
                "-o",
                "-H",
                "-d",
                "-X",
                "-u",
                "-A",
                "-e",
                "-F",
                "-T",
                "-x",
                "-b",
                "-c",
                "-K",
                "-E",
                "-w",
                "-m",
                "-r",
                "-C",
                "-U",
                "--header",
                "--output",
                "--request",
                "--user",
                "--proxy",
                "--cookie",
                "--cookie-jar",
                "--data",
                "--data-raw",
                "--data-binary",
                "--data-urlencode",
                "--form",
                "--upload-file",
                "--user-agent",
                "--referer",
                "--config",
                "--cert",
                "--key",
                "--cacert",
                "--capath",
                "--max-time",
                "--connect-timeout",
                "--retry",
                "--write-out",
                "--resolve",
                "--connect-to",
                "--json",
                "--preproxy",
                "--socks4",
                "--socks4a",
                "--socks5",
                "--socks5-hostname",
            ];
            // curl expands `{a,b}` and `[1-9]` in a URL. `-g` is not
            // trusted: no option table tells for sure that it is curl's
            // own flag and not another option's value.
            let dest = |u: &str| {
                if host_glob(u) {
                    Dest::Glob(u.trim_matches(|c| c == '"' || c == '\'').to_string())
                } else {
                    url_host(u)
                }
            };
            let mut d: Vec<Dest> = positional(a, V).into_iter().map(dest).collect();
            for (i, w) in a.iter().enumerate() {
                if w == "--url"
                    && let Some(u) = a.get(i + 1)
                {
                    d.push(dest(u));
                }
            }
            if d.is_empty() {
                d.push(Dest::Unknown);
            }
            d
        }
        "wget" => {
            const V: &[&str] = &[
                "-O",
                "-o",
                "-P",
                "-a",
                "-i",
                "-U",
                "-t",
                "-T",
                "-e",
                "--header",
                "--post-data",
                "--post-file",
                "--user",
                "--password",
                "--output-document",
                "--input-file",
            ];
            let (from_file, value_at) = wget_input(a);
            let words: Vec<String> = a
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != value_at)
                .map(|(_, w)| w.clone())
                .collect();
            let mut d: Vec<Dest> = positional(&words, V).into_iter().map(url_host).collect();
            if from_file {
                d.push(Dest::FromFile);
            }
            if d.is_empty() {
                d.push(Dest::Unknown);
            }
            d
        }
        "nc" | "ncat" | "netcat" => {
            let listens = a.iter().any(|w| {
                w == "--listen" || (w.starts_with('-') && !w.starts_with("--") && w.contains('l'))
            });
            if listens {
                vec![Dest::Serve("0.0.0.0".to_string())]
            } else {
                const V: &[&str] = &[
                    "-p", "-s", "-w", "-i", "-e", "-c", "-x", "-X", "-o", "-q", "-I", "-O", "-T",
                    "-V",
                ];
                match positional(a, V).first() {
                    Some(host) => vec![url_host(host)],
                    None => vec![Dest::Unknown],
                }
            }
        }
        "ssh" => {
            const V: &[&str] = &[
                "-b", "-c", "-D", "-E", "-e", "-F", "-I", "-i", "-J", "-L", "-l", "-m", "-O", "-o",
                "-p", "-Q", "-R", "-S", "-W", "-w", "-B",
            ];
            match positional(a, V).first() {
                Some(host) if host.contains("://") => vec![url_host(host)],
                Some(host) => vec![Dest::Host(bare_host(host))],
                None => vec![Dest::Unknown],
            }
        }
        "sftp" => {
            const V: &[&str] = &[
                "-B", "-b", "-c", "-D", "-F", "-i", "-J", "-l", "-o", "-P", "-R", "-S", "-s",
            ];
            match positional(a, V).first() {
                Some(spec) if spec.contains("://") => vec![url_host(spec)],
                Some(spec) => vec![Dest::Host(
                    remote_spec(spec).unwrap_or_else(|| bare_host(spec)),
                )],
                None => vec![Dest::Unknown],
            }
        }
        "scp" => {
            const V: &[&str] = &["-c", "-F", "-i", "-l", "-o", "-P", "-S", "-J"];
            let d: Vec<Dest> = positional(a, V)
                .into_iter()
                .filter_map(remote_spec)
                .map(Dest::Host)
                .collect();
            if d.is_empty() && !routed {
                return None;
            }
            d
        }
        "rsync" => {
            const V: &[&str] = &[
                "-e",
                "--rsh",
                "-f",
                "--filter",
                "--exclude",
                "--include",
                "--port",
                "-T",
            ];
            let d: Vec<Dest> = positional(a, V)
                .into_iter()
                .filter_map(|w| {
                    if w.starts_with("rsync://") {
                        match url_host(w) {
                            Dest::Host(h) => Some(h),
                            _ => None,
                        }
                    } else {
                        remote_spec(w)
                    }
                })
                .map(Dest::Host)
                .collect();
            if d.is_empty() {
                return None;
            }
            d
        }
        "git" => {
            let pos = positional(a, &["-C", "-c", "--git-dir", "--work-tree"]);
            match pos.first().copied() {
                Some("push") => {
                    label = "git push".to_string();
                    match pos.get(1) {
                        Some(remote) => vec![git_remote(remote)],
                        None => vec![Dest::Unknown],
                    }
                }
                Some("remote") if pos.get(1).is_some_and(|s| matches!(*s, "add" | "set-url")) => {
                    label = "git remote".to_string();
                    match pos.last() {
                        Some(url) if pos.len() >= 4 => vec![git_remote(url)],
                        _ => vec![Dest::Unknown],
                    }
                }
                // Reads from a remote: the URL as named, or the named
                // remote's URL from the workspace's git config.
                Some(verb @ ("clone" | "fetch" | "pull" | "ls-remote")) => {
                    label = format!("git {verb}");
                    // A rewrite rule (`url.X.insteadOf`) hides where it goes.
                    if a.iter()
                        .any(|w| w.to_ascii_lowercase().contains("insteadof"))
                    {
                        return Some((label, vec![Dest::Var]));
                    }
                    let pos = positional(a, GIT_READ_VALUED);
                    let all = a.iter().any(|w| w == "--all" || w == "--multiple");
                    match pos.get(1).copied() {
                        Some(r) if r.contains("://") || remote_spec(r).is_some() => {
                            vec![git_remote(r)]
                        }
                        // A local path to clone or fetch from.
                        Some(r) if r.starts_with(['/', '.', '~']) => return None,
                        _ if verb == "clone" => return None,
                        _ if all => vec![Dest::GitRemote("*".to_string())],
                        Some(r) => vec![Dest::GitRemote(r.to_string())],
                        None => vec![Dest::GitRemote("origin".to_string())],
                    }
                }
                Some("submodule") if pos.get(1).is_some_and(|s| *s == "update") => {
                    label = "git submodule update".to_string();
                    vec![Dest::GitSubmodules]
                }
                _ => return None,
            }
        }
        // Package installs reach a registry: the one named on the
        // command line, else the tool's public default.
        "npm" | "pnpm" | "yarn" | "pip" | "pip3" | "uv" | "cargo" | "go" | "gem" | "brew" => {
            let (l, d) = package_install(prog, a)?;
            label = l;
            d
        }
        p if p.starts_with("python") => {
            let m = a.iter().position(|w| w == "-m")?;
            // `python -m pip install`: as pip.
            if a.get(m + 1).is_some_and(|x| x == "pip" || x == "pip3") {
                let (l, d) = package_install("pip", &a[m + 2..])?;
                return Some((format!("{p} -m {l}"), d));
            }
            label = "python -m http.server".to_string();
            if !a.get(m + 1).is_some_and(|x| x.starts_with("http")) {
                return None;
            }
            let bind = a.iter().enumerate().find_map(|(i, w)| {
                if w == "--bind" || w == "-b" {
                    a.get(i + 1).cloned()
                } else {
                    w.strip_prefix("--bind=").map(str::to_string)
                }
            });
            vec![Dest::Serve(bind.unwrap_or_else(|| "0.0.0.0".to_string()))]
        }
        "openssl" => {
            if !a.first().is_some_and(|x| x == "s_client") {
                return None;
            }
            label = "openssl s_client".to_string();
            let target = a.iter().enumerate().find_map(|(i, w)| {
                if w == "-connect" {
                    a.get(i + 1).cloned()
                } else {
                    w.strip_prefix("-connect=").map(str::to_string)
                }
            });
            vec![Dest::Host(bare_host(
                target.as_deref().unwrap_or("localhost"),
            ))]
        }
        "socat" => {
            let d: Vec<Dest> = a
                .iter()
                .filter(|w| !w.starts_with('-'))
                .filter_map(|w| socat_dest(w))
                .collect();
            if d.is_empty() {
                return None;
            }
            d
        }
        "telnet" | "ftp" | "tftp" | "lftp" => {
            const V: &[&str] = &["-l", "-b", "-e", "-n", "-s", "-u", "-p", "-P", "-c"];
            match positional(a, V).first() {
                Some(w) if w.contains("://") => vec![url_host(w)],
                Some(w) => vec![host_dest(w)],
                None => vec![Dest::Unknown],
            }
        }
        "gh" => {
            let pos = positional(a, &["-R", "--repo", "--hostname"]);
            let uploads = matches!(
                pos.as_slice(),
                ["gist", "create" | "edit", ..] | ["release", "upload" | "create", ..]
            );
            if !uploads {
                return None;
            }
            label = format!("gh {} {}", pos[0], pos[1]);
            let host = option_values(a, &["--hostname"])
                .into_iter()
                .map(|(_, v)| v)
                .next()
                .unwrap_or_else(|| "api.github.com".to_string());
            vec![host_dest(&host)]
        }
        "aws" | "gsutil" | "gcloud" | "az" => {
            const V: &[&str] = &[
                "--profile",
                "--region",
                "--endpoint-url",
                "--output",
                "--project",
                "--account-name",
                "-o",
            ];
            let pos = positional(a, V);
            let endpoint = option_values(a, &["--endpoint-url"])
                .into_iter()
                .map(|(_, v)| url_host(&v))
                .next();
            let host = match (prog, pos.first().copied()) {
                ("aws", Some("s3" | "s3api")) => "s3.amazonaws.com".to_string(),
                ("gsutil", _) | ("gcloud", Some("storage")) => "storage.googleapis.com".to_string(),
                ("az", Some("storage")) => match option_values(a, &["--account-name"]).first() {
                    Some((_, acct)) => format!("{acct}.blob.core.windows.net"),
                    None => "blob.core.windows.net".to_string(),
                },
                _ => return None,
            };
            label = match pos.first() {
                Some(sub) => format!("{prog} {sub}"),
                None => prog.to_string(),
            };
            vec![endpoint.unwrap_or_else(|| host_dest(&host))]
        }
        "rclone" => {
            // `remote:path` names a remote from rclone's config file.
            let remote = positional(a, &["--config", "-c"])
                .iter()
                .skip(1)
                .any(|w| w.starts_with(':') || remote_spec(w).is_some());
            if !remote {
                return None;
            }
            vec![Dest::Opaque]
        }
        _ => return None,
    };
    Some((label, dests))
}

/// Where routing sends a network tool's bytes, whatever host its URL
/// names: proxy variables in front of it, curl's proxy, SOCKS,
/// `--connect-to` and `--resolve` values, wget's `-e *_proxy=`, and ssh's
/// `-J` / `ProxyJump` (a `ProxyCommand` cannot be named, so it asks).
fn routes(s: &Seg, h: &Head, prog: &str) -> Vec<Dest> {
    let mut d = Vec::new();
    let end = h.prog.unwrap_or(s.words.len());
    for w in &s.words[..end] {
        if is_assignment(w)
            && let Some((k, v)) = w.split_once('=')
            && PROXY_VARS.contains(&k.to_ascii_lowercase().as_str())
            && !v.is_empty()
        {
            d.push(url_host(v));
        }
    }
    let a = args(s, h);
    match prog {
        "curl" => {
            for (opt, v) in option_values(a, CURL_ROUTES) {
                match opt.as_str() {
                    "--connect-to" => {
                        let parts = colon_fields(&v);
                        if let Some(h2) = parts.get(2).filter(|x| !x.is_empty()) {
                            d.push(host_dest(h2));
                        }
                    }
                    "--resolve" => {
                        let v = v.trim_start_matches('+');
                        if !v.starts_with('-') {
                            let parts = colon_fields(v);
                            for addr in parts.iter().skip(2).flat_map(|x| x.split(',')) {
                                if !addr.is_empty() {
                                    d.push(host_dest(addr));
                                }
                            }
                        }
                    }
                    _ => d.push(url_host(&v)),
                }
            }
            // A config file can name any proxy or host: it asks.
            if !option_values(a, &["-K", "--config"]).is_empty() {
                d.push(Dest::Opaque);
            }
        }
        "wget" => {
            for (_, v) in option_values(a, &["-e", "--execute"]) {
                if let Some((k, val)) = v.split_once('=')
                    && k.trim().to_ascii_lowercase().ends_with("_proxy")
                {
                    d.push(url_host(val.trim()));
                }
            }
        }
        // `git -c http.proxy=…` (`https.proxy`, `http.<url>.proxy`).
        "git" => {
            for (_, v) in option_values(a, &["-c"]) {
                if let Some((k, val)) = v.split_once('=') {
                    let k = k.trim().to_ascii_lowercase();
                    if (k.starts_with("http.") || k.starts_with("https."))
                        && k.ends_with(".proxy")
                        && !val.trim().is_empty()
                    {
                        d.push(url_host(val.trim()));
                    }
                }
            }
        }
        // `nc -x proxy[:port]`, `ncat --proxy host[:port]`: the proxy is
        // reached first.
        "nc" | "ncat" | "netcat" => {
            for (_, v) in option_values(a, &["-x", "--proxy"]) {
                d.push(host_dest(&v));
            }
        }
        "ssh" | "scp" | "sftp" => {
            for (opt, v) in option_values(a, &["-J", "-o"]) {
                if opt == "-J" {
                    d.extend(jump_hosts(&v));
                    continue;
                }
                let v = v.trim();
                let cut = v
                    .find(|c: char| c == '=' || c.is_whitespace())
                    .unwrap_or(v.len());
                let key = v[..cut].to_ascii_lowercase();
                let val = v[cut..].trim_start_matches(|c: char| c == '=' || c.is_whitespace());
                match key.as_str() {
                    "proxyjump" => d.extend(jump_hosts(val)),
                    // The address actually dialled, whatever the
                    // positional host says.
                    "hostname" if !val.is_empty() => d.push(host_dest(val)),
                    "proxycommand" if !val.eq_ignore_ascii_case("none") => d.push(Dest::Opaque),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    d
}

/// `(option, value)` for each of `opts` in `a`: `-x V`, `-xV`, `-sSx V`,
/// `--opt V`, `--opt=V`.
fn option_values(a: &[String], opts: &[&str]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        if w == "--" {
            break;
        }
        if opts.contains(&w) {
            if let Some(v) = a.get(i + 1) {
                out.push((w.to_string(), v.clone()));
            }
            i += 2;
            continue;
        }
        if let Some((k, v)) = w.split_once('=')
            && k.starts_with("--")
            && opts.contains(&k)
        {
            out.push((k.to_string(), v.to_string()));
        } else if w.starts_with('-') && !w.starts_with("--") && w.len() > 2 {
            // A cluster of short flags: `-sSx HOST`, `-xHOST`, `-vt DIR`.
            for (pos, c) in w[1..].char_indices() {
                let short = format!("-{c}");
                if opts.contains(&short.as_str()) {
                    let rest = &w[1 + pos + c.len_utf8()..];
                    if !rest.is_empty() {
                        out.push((short, rest.to_string()));
                    } else if let Some(v) = a.get(i + 1) {
                        out.push((short, v.clone()));
                        i += 1;
                    }
                    break;
                }
                if !c.is_ascii_alphanumeric() {
                    break;
                }
            }
        }
        i += 1;
    }
    out
}

/// `a:b:[::1]:d` split on colons outside brackets.
fn colon_fields(v: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut depth = 0usize;
    for c in v.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => {
                out.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    out
}

/// A bare host word as a destination; a hidden one asks.
fn host_dest(h: &str) -> Dest {
    if h.contains('$') || h.contains('`') {
        return Dest::Var;
    }
    let b = bare_host(h);
    if b.is_empty() {
        Dest::Var
    } else {
        Dest::Host(b)
    }
}

/// ssh's `-J` / `ProxyJump` list: `[user@]host[:port],...` or URLs.
fn jump_hosts(v: &str) -> Vec<Dest> {
    v.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty() && !x.eq_ignore_ascii_case("none"))
        .map(|x| {
            if x.contains("://") {
                url_host(x)
            } else {
                host_dest(x)
            }
        })
        .collect()
}

/// A git remote: a URL or scp-style spec names a host; a remote name does
/// not (its URL lives in the repository's config).
/// Valued options of `git clone|fetch|pull|ls-remote`.
const GIT_READ_VALUED: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "-b",
    "--branch",
    "--depth",
    "-o",
    "--origin",
    "--reference",
    "--config",
    "--template",
    "-u",
    "--upload-pack",
    "-j",
    "--jobs",
    "--filter",
    "--separate-git-dir",
    "--shallow-since",
    "--shallow-exclude",
    "--deepen",
    "--refmap",
    "--server-option",
    "--recurse-submodules-default",
];

/// A package install's label and the registry it reaches; `None` when
/// the words do not install or add anything from a registry.
fn package_install(prog: &str, a: &[String]) -> Option<(String, Vec<Dest>)> {
    let pos = positional(
        a,
        &[
            "--registry",
            "-i",
            "--index-url",
            "--extra-index-url",
            "--default-index",
            "--index",
            "--source",
            "-r",
            "--requirement",
            "-c",
            "--constraint",
            "--prefix",
            "--target",
            "-t",
            "--root",
            "--git",
            "--path",
            "--branch",
            "--tag",
            "--rev",
            "--version",
            "--features",
            "-F",
            "--cwd",
            "-C",
            "--dir",
            "--filter",
        ],
    );
    let verb = pos.first().copied()?;
    let flag = |f: &str| a.iter().any(|w| w == f);
    let values = |opts: &[&str]| -> Vec<Dest> {
        option_values(a, opts)
            .into_iter()
            .map(|(_, v)| {
                if v.contains("://") {
                    url_host(&v)
                } else {
                    host_dest(&v)
                }
            })
            .collect()
    };
    let (label, default, named) = match prog {
        "npm" | "pnpm" | "yarn" => {
            if !matches!(
                verb,
                "install" | "i" | "add" | "ci" | "update" | "up" | "upgrade"
            ) {
                return None;
            }
            (
                format!("{prog} {verb}"),
                "registry.npmjs.org",
                values(&["--registry"]),
            )
        }
        "pip" | "pip3" => {
            if !matches!(verb, "install" | "download" | "wheel") || flag("--no-index") {
                return None;
            }
            let mut named = values(&["-i", "--index-url"]);
            let extra = values(&["--extra-index-url"]);
            if named.is_empty() {
                named.push(host_dest("pypi.org"));
            }
            named.extend(extra);
            return Some((format!("{prog} {verb}"), named));
        }
        "uv" => {
            let sub = match (verb, pos.get(1).copied()) {
                ("pip", Some(v @ ("install" | "sync" | "compile"))) => format!("pip {v}"),
                ("tool", Some(v @ ("install" | "run"))) => format!("tool {v}"),
                (v @ ("add" | "sync" | "lock"), _) => v.to_string(),
                _ => return None,
            };
            if flag("--offline") {
                return None;
            }
            let mut named = values(&["-i", "--index-url", "--default-index"]);
            let extra = values(&["--extra-index-url", "--index"]);
            if named.is_empty() {
                named.push(host_dest("pypi.org"));
            }
            named.extend(extra);
            return Some((format!("uv {sub}"), named));
        }
        "cargo" => {
            if !matches!(verb, "install" | "add") || flag("--offline") || flag("--frozen") {
                return None;
            }
            let git = values(&["--git"]);
            if !git.is_empty() {
                return Some((format!("cargo {verb}"), git));
            }
            if !option_values(a, &["--path"]).is_empty() {
                return None;
            }
            let named = values(&["--index"]);
            (format!("cargo {verb}"), "crates.io", named)
        }
        "go" => {
            if verb != "get" {
                return None;
            }
            ("go get".to_string(), "proxy.golang.org", Vec::new())
        }
        "gem" => {
            if !matches!(verb, "install" | "update") || flag("--local") || flag("-l") {
                return None;
            }
            (
                "gem ".to_string() + verb,
                "rubygems.org",
                values(&["--source", "-s"]),
            )
        }
        "brew" => {
            if !matches!(verb, "install" | "reinstall" | "upgrade" | "fetch" | "tap") {
                return None;
            }
            (format!("brew {verb}"), "formulae.brew.sh", Vec::new())
        }
        _ => return None,
    };
    let dests = if named.is_empty() {
        vec![host_dest(default)]
    } else {
        named
    };
    Some((label, dests))
}

/// The URLs of the workspace's git remotes, as destinations: the remote
/// `name` (`*` for every remote) from its git config, or with `None` the
/// submodules in `.gitmodules`. A remote the config does not name, or a
/// config that rewrites URLs (`insteadOf`), is a destination the command
/// does not name: it asks.
fn git_remote_urls(workspace: &std::path::Path, name: Option<&str>) -> Vec<Dest> {
    let text = match name {
        Some(_) => git_config_text(workspace),
        None => std::fs::read_to_string(workspace.join(".gitmodules")).ok(),
    };
    let Some(text) = text else {
        return vec![Dest::Var];
    };
    if text.to_ascii_lowercase().contains("insteadof") {
        return vec![Dest::Var];
    }
    let mut section = String::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            section = l.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("url") {
            continue;
        }
        let wanted = match name {
            None => section.starts_with("submodule"),
            Some("*") => section.starts_with("remote "),
            Some(n) => {
                let quoted = format!("remote \"{n}\"");
                section == quoted
            }
        };
        if wanted {
            let url = v.trim().trim_matches('"');
            match git_remote(url) {
                // A local path: nothing leaves the machine.
                Dest::Unknown => {}
                d => out.push(d),
            }
        }
    }
    if out.is_empty() && name.is_some_and(|n| n != "*") {
        return vec![Dest::Var];
    }
    out
}

/// The workspace's git config text: `.git/config`, or for a worktree
/// (`.git` a file naming its git folder) the shared config.
fn git_config_text(workspace: &std::path::Path) -> Option<String> {
    let dot = workspace.join(".git");
    if dot.is_dir() {
        return std::fs::read_to_string(dot.join("config")).ok();
    }
    let pointer = std::fs::read_to_string(&dot).ok()?;
    let dir = pointer.trim().strip_prefix("gitdir:")?.trim();
    let dir = workspace.join(dir);
    let common = std::fs::read_to_string(dir.join("commondir"))
        .ok()
        .map(|c| dir.join(c.trim()))
        .unwrap_or(dir);
    std::fs::read_to_string(common.join("config")).ok()
}

fn git_remote(r: &str) -> Dest {
    if r.contains("://") {
        url_host(r)
    } else if let Some(h) = remote_spec(r) {
        Dest::Host(h)
    } else {
        Dest::Unknown
    }
}

#[cfg(test)]
mod operand_tests {
    use super::*;

    fn words(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn stream_devices_are_known_by_their_text() {
        for t in [
            "/dev/null",
            "'/dev/null'",
            "/dev/stderr",
            "/dev/stdin",
            "/dev/tty",
            "/dev/fd/3",
            "/dev/tcp/example.com/443",
            "/dev/udp/10.0.0.1/53",
        ] {
            assert!(stream_target(t), "{t}");
            assert!(is_stream(Path::new(t.trim_matches('\''))), "{t}");
        }
        // Another case is the same device only where names fold.
        assert_eq!(
            stream_target("/DEV/NULL"),
            cfg!(any(windows, target_os = "macos"))
        );
        for t in [
            "/dev/sda",
            "/dev/null/x",
            "/dev/fd/",
            "/dev/fd/3/x",
            "/dev/fd/../../etc/passwd",
            "/dev/fd/{..,..}/{..,..}/etc/profile.d/a.sh",
            "/dev/fd/*",
            "/dev/fd/$x",
            "/dev/tcp/../../etc/passwd",
            "/dev/tcp/{..,..}/{..,..}/etc/x",
            "/dev/tcp/host/80/x",
            "/dev/tcp/host",
            "/devx/null",
            "null",
            "NUL",
            "con:",
            "./nul.txt",
            r"\dev\null",
        ] {
            assert!(!stream_target(t), "{t}");
            assert!(!is_stream(Path::new(t)), "{t}");
        }
    }

    #[test]
    fn read_operands_are_the_input_and_identity_files() {
        let got = read_operands(Some("dd"), &words(&["if=/dev/zero", "of=/tmp/x", "bs=1k"]));
        assert_eq!(got, ["/dev/zero"]);
        let got = read_operands(
            Some("ssh"),
            &words(&["-i", "/home/u/.ssh/id", "-F/etc/ssh/c", "h"]),
        );
        assert_eq!(got, ["/home/u/.ssh/id", "/etc/ssh/c"]);
        // `-i` is no input file for other programs (`sed -i`, `cp -i`).
        assert!(read_operands(Some("sed"), &words(&["-i", "/etc/x"])).is_empty());
        assert!(read_operands(Some("ln"), &words(&["-sf", "/c/x", "/etc/profile.d/a"])).is_empty());
    }

    #[test]
    fn a_path_also_given_as_a_plain_operand_is_not_only_read() {
        let a = words(&["--input=/etc/bash.bashrc", "/etc/bash.bashrc"]);
        assert!(!only_read(Some("tool"), &a, "/etc/bash.bashrc"));
        let a = words(&["if=/dev/zero", "of=out.bin"]);
        assert!(only_read(Some("dd"), &a, "/dev/zero"));
        assert!(!only_read(Some("dd"), &a, "out.bin"));
        let a = words(&["-i", "/etc/ssh/id", "host"]);
        assert!(only_read(Some("ssh"), &a, "/etc/ssh/id"));
        let a = words(&["-i", "/etc/ssh/id", "/etc/ssh/id", "host:/x"]);
        assert!(!only_read(Some("scp"), &a, "/etc/ssh/id"));
    }

    #[test]
    fn a_socket_name_is_judged_in_any_temp_folder() {
        let temps = [PathBuf::from("/tmp"), PathBuf::from("/var/tmpx/T")];
        for p in [
            "/var/tmpx/T/govrun-*/a.sock",
            "/var/tmpx/T/govrun-501/a.sock",
            "/tmp/govrun-{501,0}/x.sock",
            "/tmp/govrun-user",
            // The disk may not tell case apart.
            "/TMP/govrun-*/x.sock",
            "/Var/Tmpx/T/GOVRUN-501/a.sock",
        ] {
            assert!(temp_socket_like(Path::new(p), &temps), "{p}");
        }
        for p in [
            "/var/tmpx/T/govrun-task.txt",
            "/var/tmpx/T/notes/govrun-501",
            "/tmp/other",
            "/srv/govrun-501",
        ] {
            assert!(!temp_socket_like(Path::new(p), &temps), "{p}");
        }
        for t in [
            "$tmpdir/govrun-$uid/x.sock",
            "${tmpdir}/govrun-*/x.sock",
            "$tmpdir/govrun-501",
        ] {
            assert!(socket_fallback(t), "{t}");
        }
        assert!(!socket_fallback("$tmpdir/govrun-notes.txt"));
    }

    #[test]
    fn only_the_sockets_short_folder_or_a_pattern_for_it_is_the_socket_folder() {
        for t in [
            "/tmp/govrun-501",
            "/tmp/govrun-501/x.sock",
            "/tmp/govrun-user/x",
            "/tmp/govrun-*",
            "/tmp/govrun-$uid/x",
            "/tmp/govrun-{501,x}/id.sock",
            "/tmp/govrun-{500..502}/id.sock",
            "/tmp/govrun-@(501)/x",
            "/tmp/govrun-!(x)/x",
            "/tmp/govrun-",
            "/tmp/govrun-5*",
            "/tmp/govrun-50{1,2}/x",
            "/tmp/govrun-u*",
            "/tmp/govrun-us?r",
        ] {
            assert!(socket_fallback(t), "{t}");
        }
        for t in [
            "/tmp/govrun-task123.txt",
            "/tmp/govrun-notes.md",
            "/tmp/other/govrun-1",
            // A pattern whose written start can never begin the folder's name.
            "/tmp/govrun-bench-*",
            "/tmp/govrun-eval-*",
            "/tmp/govrun-cwd-{a,b}",
            "/tmp/govrun-501x*",
        ] {
            assert!(!socket_fallback(t), "{t}");
        }
    }
}
