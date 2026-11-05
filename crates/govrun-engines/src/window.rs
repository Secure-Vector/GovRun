//! Opening a new OS terminal window that runs one command (`govrun
//! attach 1a2b3c4d`, `govrun launch`). Only on the user's key press, and
//! always as an argv array: nothing goes through a shell string except
//! the macOS AppleScript path, which quotes every piece for the shell
//! (`'` as `'\''`), escapes `\` and `"` for the AppleScript string, and
//! refuses only control characters (newlines among them). On
//! Windows, `wt.exe` and `cmd /c start` parse their line again, so their
//! metacharacters are refused ([`windows_safe`]).
//!
//! Tests never open a window: [`Spawner::dry_run`] records the argv it
//! would run instead.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// The platform whose terminals are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Linux,
    Windows,
}

impl Os {
    /// This build's platform (other Unixes try the Linux list).
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// What the plan reads from the environment.
pub struct Env<'a> {
    pub var: &'a dyn Fn(&str) -> Option<String>,
    /// True when a program of that name is on `PATH`.
    pub have: &'a dyn Fn(&str) -> bool,
}

/// A window opened, by the argv that opened it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub argv: Vec<String>,
}

impl Opened {
    /// The terminal's name, for the message: `Terminal`, `iTerm`, `wt.exe`.
    pub fn via(&self) -> String {
        let prog = self.argv.first().map(String::as_str).unwrap_or("");
        if prog == "osascript" {
            let script = self.argv.get(2).map(String::as_str).unwrap_or("");
            return if script.contains("\"iTerm\"") {
                "iTerm".to_string()
            } else {
                "Terminal".to_string()
            };
        }
        Path::new(prog)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// No terminal could be opened: the command to paste into one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub command: String,
}

/// True when `s` may go into the AppleScript path: anything but a
/// control character (a newline would end the typed command). Quotes,
/// `$` and the rest are escaped by [`sh_quote`] and [`applescript_string`].
pub fn applescript_safe(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

/// `s` as one shell word: single-quoted, each `'` as `'\''`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `s` inside an AppleScript string literal: `\` and `"` escaped.
pub fn applescript_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// True when `s` may go to `wt.exe` or `cmd /c start`: both parse their
/// command line again (`;` splits a `wt` command; `&`, `|`, `<`, `>`,
/// `^`, `%`, `!`, `"` and brackets mean something to `cmd`), so any of
/// those, or a control character, is refused.
pub fn windows_safe(s: &str) -> bool {
    !s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                ';' | '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | '(' | ')'
            )
    })
}

/// `cmd` as the user would type it: arguments with a space are quoted.
/// Control characters are dropped (they would act on the terminal it is
/// shown in); a word with anything but plain characters is shell-quoted.
pub fn paste_line(cmd: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._=:@%+,-".contains(c);
    cmd.iter()
        .map(|a| {
            let a: String = a.chars().filter(|c| !c.is_control()).collect();
            if !a.is_empty() && a.chars().all(plain) {
                a
            } else {
                sh_quote(&a)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `cd '<cwd>' && exec '<a>' '<b>'` with every piece shell-quoted, then
/// escaped for the AppleScript string it goes in; `None` when a piece
/// holds a control character.
fn mac_shell_line(cmd: &[String], cwd: &Path) -> Option<String> {
    let cwd = cwd.to_str()?;
    if !applescript_safe(cwd) || !cmd.iter().all(|a| applescript_safe(a)) {
        return None;
    }
    let args: Vec<String> = cmd.iter().map(|a| sh_quote(a)).collect();
    let line = format!("cd {} && exec {}", sh_quote(cwd), args.join(" "));
    Some(applescript_string(&line))
}

/// The argvs to try, in order, to open a window running `cmd` in `cwd`.
/// Empty when none applies (then the user pastes [`paste_line`]).
pub fn plan(os: Os, cmd: &[String], cwd: &Path, env: &Env) -> Vec<Vec<String>> {
    if cmd.is_empty() {
        return Vec::new();
    }
    let s = |x: &str| x.to_string();
    let with = |head: &[&str]| -> Vec<String> {
        head.iter()
            .map(|h| h.to_string())
            .chain(cmd.iter().cloned())
            .collect()
    };
    let mut out = Vec::new();
    match os {
        Os::Mac => {
            let Some(line) = mac_shell_line(cmd, cwd) else {
                return out;
            };
            if (env.var)("TERM_PROGRAM").as_deref() == Some("iTerm.app") {
                out.push(vec![
                    s("osascript"),
                    s("-e"),
                    s("tell application \"iTerm\""),
                    s("-e"),
                    s("create window with default profile"),
                    s("-e"),
                    format!("tell current session of current window to write text \"{line}\""),
                    s("-e"),
                    s("end tell"),
                ]);
            }
            out.push(vec![
                s("osascript"),
                s("-e"),
                format!("tell application \"Terminal\" to do script \"{line}\""),
                s("-e"),
                s("tell application \"Terminal\" to activate"),
            ]);
        }
        Os::Linux => {
            let display = ["DISPLAY", "WAYLAND_DISPLAY"]
                .iter()
                .any(|k| (env.var)(k).is_some_and(|v| !v.is_empty()));
            if !display {
                return out;
            }
            if let Some(t) = (env.var)("TERMINAL").filter(|t| !t.trim().is_empty()) {
                let t = t.trim().to_string();
                if !t.contains(char::is_whitespace) && (env.have)(&t) {
                    out.push(
                        [t, s("-e")]
                            .into_iter()
                            .chain(cmd.iter().cloned())
                            .collect(),
                    );
                }
            }
            let cwd_flag = format!("--working-directory={}", cwd.display());
            let table: [(&str, Vec<String>); 6] = [
                ("x-terminal-emulator", with(&["x-terminal-emulator", "-e"])),
                (
                    "gnome-terminal",
                    [s("gnome-terminal"), cwd_flag, s("--")]
                        .into_iter()
                        .chain(cmd.iter().cloned())
                        .collect(),
                ),
                ("konsole", with(&["konsole", "-e"])),
                ("alacritty", with(&["alacritty", "-e"])),
                ("kitty", with(&["kitty"])),
                ("wezterm", with(&["wezterm", "start", "--"])),
            ];
            for (prog, argv) in table {
                if (env.have)(prog) {
                    out.push(argv);
                }
            }
        }
        Os::Windows => {
            let cwd = cwd.display().to_string();
            if !windows_safe(&cwd) || !cmd.iter().all(|a| windows_safe(a)) {
                return out;
            }
            if (env.have)("wt.exe") {
                out.push(
                    [s("wt.exe"), s("-w"), s("new"), s("-d"), cwd.clone()]
                        .into_iter()
                        .chain(cmd.iter().cloned())
                        .collect(),
                );
            }
            out.push(
                [s("cmd"), s("/c"), s("start"), s(""), s("/D"), cwd]
                    .into_iter()
                    .chain(cmd.iter().cloned())
                    .collect(),
            );
        }
    }
    out
}

/// True when `prog` is an executable file in a `PATH` folder.
pub fn on_path(prog: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|d| {
        let p = d.join(prog);
        p.is_file() || (cfg!(windows) && p.with_extension("exe").is_file())
    })
}

/// Opens windows for real, or (tests) records what it would run.
#[derive(Clone, Default)]
pub struct Spawner {
    dry: Option<Arc<Mutex<Vec<Vec<String>>>>>,
    /// Every command a dry run was asked to open, found or not.
    asked: Option<Arc<Mutex<Vec<Vec<String>>>>>,
    /// The dry run finds no terminal (tests of the paste fallback).
    dry_unavailable: bool,
}

impl Spawner {
    /// Opens real windows.
    pub fn real() -> Spawner {
        Spawner::default()
    }

    /// Records the argv of the first candidate instead of running it.
    pub fn dry_run() -> Spawner {
        Spawner {
            dry: Some(Arc::new(Mutex::new(Vec::new()))),
            asked: Some(Arc::new(Mutex::new(Vec::new()))),
            dry_unavailable: false,
        }
    }

    /// A dry run in which no terminal is available.
    pub fn dry_run_unavailable() -> Spawner {
        Spawner {
            dry: Some(Arc::new(Mutex::new(Vec::new()))),
            asked: Some(Arc::new(Mutex::new(Vec::new()))),
            dry_unavailable: true,
        }
    }

    /// The argvs a dry run recorded, oldest first.
    pub fn recorded(&self) -> Vec<Vec<String>> {
        self.dry
            .as_ref()
            .map(|d| d.lock().map(|v| v.clone()).unwrap_or_default())
            .unwrap_or_default()
    }

    /// The commands a dry run was asked to open, oldest first (whatever
    /// this platform's terminals made of them).
    pub fn requested(&self) -> Vec<Vec<String>> {
        self.asked
            .as_ref()
            .map(|d| d.lock().map(|v| v.clone()).unwrap_or_default())
            .unwrap_or_default()
    }

    /// Opens a window running `cmd` in `cwd`: the first terminal of
    /// [`plan`] that starts; `Unavailable` with the command to paste when
    /// none does.
    pub fn open(&self, cmd: &[String], cwd: &Path) -> Result<Opened, Unavailable> {
        let unavailable = || Unavailable {
            command: paste_line(cmd),
        };
        let var = |k: &str| std::env::var(k).ok();
        let env = Env {
            var: &var,
            have: &on_path,
        };
        if let Some(dry) = &self.dry {
            if let Some(a) = &self.asked
                && let Ok(mut a) = a.lock()
            {
                a.push(cmd.to_vec());
            }
            if self.dry_unavailable {
                return Err(unavailable());
            }
            // The plan for this platform, with every terminal present.
            let all = |_: &str| true;
            let env = Env {
                var: &var,
                have: &all,
            };
            let argv = plan(Os::current(), cmd, cwd, &env)
                .into_iter()
                .next()
                .ok_or_else(unavailable)?;
            if let Ok(mut d) = dry.lock() {
                d.push(argv.clone());
            }
            return Ok(Opened { argv });
        }
        for argv in plan(Os::current(), cmd, cwd, &env) {
            let Some((prog, args)) = argv.split_first() else {
                continue;
            };
            let mut command = Command::new(prog);
            command
                .args(args)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // Launcher-only switches never reach a new window.
            for k in govrun_core::switches::LAUNCHER_ONLY_ENV {
                command.env_remove(k);
            }
            // The window must not be the caller's descendant: a harness
            // refuses its own descendants on its session socket, and a
            // launcher opened by `/launcher` must reach it.
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // SAFETY: fork, setsid and _exit are async-signal-safe;
                // the first child exits at once and the second (reparented
                // to init) goes on to exec.
                unsafe {
                    command.pre_exec(|| {
                        match libc::fork() {
                            -1 => return Err(std::io::Error::last_os_error()),
                            0 => {}
                            _ => libc::_exit(0),
                        }
                        libc::setsid();
                        Ok(())
                    });
                }
            }
            let spawned = {
                let _spawning = govrun_core::spawnlock::spawning();
                command.spawn()
            };
            if let Ok(mut child) = spawned {
                // Reaped off the caller's thread: a terminal launcher can
                // take a moment to return.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(Opened { argv });
            }
        }
        Err(unavailable())
    }
}

/// Opens a window running `cmd` in `cwd` for real.
pub fn open_terminal_window(cmd: &[String], cwd: &Path) -> Result<Opened, Unavailable> {
    Spawner::real().open(cmd, cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd() -> Vec<String> {
        vec![
            "/usr/local/bin/govrun".to_string(),
            "attach".to_string(),
            "1a2b3c4d".to_string(),
        ]
    }

    fn env_with<'a>(
        var: &'a dyn Fn(&str) -> Option<String>,
        have: &'a dyn Fn(&str) -> bool,
    ) -> Env<'a> {
        Env { var, have }
    }

    #[test]
    fn macos_uses_terminal_and_iterm_first_when_it_runs_there() {
        let none = |_: &str| None;
        let all = |_: &str| true;
        let p = plan(
            Os::Mac,
            &cmd(),
            Path::new("/Users/me/repo"),
            &env_with(&none, &all),
        );
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0],
            vec![
                "osascript",
                "-e",
                "tell application \"Terminal\" to do script \"cd '/Users/me/repo' && exec '/usr/local/bin/govrun' 'attach' '1a2b3c4d'\"",
                "-e",
                "tell application \"Terminal\" to activate",
            ]
        );
        let iterm = |k: &str| (k == "TERM_PROGRAM").then(|| "iTerm.app".to_string());
        let p = plan(Os::Mac, &cmd(), Path::new("/r"), &env_with(&iterm, &all));
        assert_eq!(p.len(), 2);
        assert!(p[0][2].contains("\"iTerm\""));
        assert_eq!(Opened { argv: p[0].clone() }.via(), "iTerm");
        assert_eq!(Opened { argv: p[1].clone() }.via(), "Terminal");
    }

    #[test]
    fn the_applescript_path_escapes_and_refuses_only_control_characters() {
        let none = |_: &str| None;
        let all = |_: &str| true;
        let env = env_with(&none, &all);
        for bad in ["a\nb", "a\rb", "a\u{1b}[2J", "a\tb"] {
            let mut c = cmd();
            c.push(bad.to_string());
            assert!(
                plan(Os::Mac, &c, Path::new("/r"), &env).is_empty(),
                "{bad:?}"
            );
            assert!(
                plan(Os::Mac, &cmd(), Path::new(bad), &env).is_empty(),
                "{bad:?}"
            );
        }
        // A prompt with punctuation, in an iCloud Drive folder.
        let cwd = "/Users/me/Library/Mobile Documents/com~apple~CloudDocs/repo";
        let mut c = cmd();
        c.push("--".into());
        c.push("fix it, don't ask? see: ~/notes @ \"v2\" \\ $(rm) `x`".into());
        let p = plan(Os::Mac, &c, Path::new(cwd), &env);
        assert_eq!(p.len(), 1);
        let script = &p[0][2];
        let line = script
            .strip_prefix("tell application \"Terminal\" to do script \"")
            .and_then(|r| r.strip_suffix('"'))
            .unwrap();
        // Undo the AppleScript escapes: the shell line it hands over.
        let mut shell = String::new();
        let mut it = line.chars();
        while let Some(ch) = it.next() {
            if ch == '\\' {
                let next = it.next().unwrap();
                assert!(next == '\\' || next == '"', "only \\ and \" escaped");
                shell.push(next);
            } else {
                assert_ne!(ch, '"', "no bare quote ends the string");
                shell.push(ch);
            }
        }
        assert_eq!(
            shell,
            "cd '/Users/me/Library/Mobile Documents/com~apple~CloudDocs/repo' && exec \
             '/usr/local/bin/govrun' 'attach' '1a2b3c4d' '--' \
             'fix it, don'\\''t ask? see: ~/notes @ \"v2\" \\ $(rm) `x`'"
        );
        assert!(applescript_safe("/Users/me/My Repo/x_y-1.2"));
    }

    #[test]
    fn the_paste_line_quotes_for_a_shell_and_drops_control_characters() {
        let c: Vec<String> = ["govrun", "attach", "1a2b", "it's", "a b", "x\u{1b}[2Jy", ""]
            .map(String::from)
            .to_vec();
        assert_eq!(
            paste_line(&c),
            "govrun attach 1a2b 'it'\\''s' 'a b' 'x[2Jy' ''"
        );
    }

    #[test]
    fn linux_tries_terminal_then_the_table_and_needs_a_display() {
        let var = |k: &str| match k {
            "DISPLAY" => Some(":0".to_string()),
            "TERMINAL" => Some("foot".to_string()),
            _ => None,
        };
        let all = |_: &str| true;
        let p = plan(Os::Linux, &cmd(), Path::new("/r"), &env_with(&var, &all));
        let heads: Vec<&str> = p.iter().map(|a| a[0].as_str()).collect();
        assert_eq!(
            heads,
            [
                "foot",
                "x-terminal-emulator",
                "gnome-terminal",
                "konsole",
                "alacritty",
                "kitty",
                "wezterm"
            ]
        );
        assert_eq!(
            p[0],
            ["foot", "-e", "/usr/local/bin/govrun", "attach", "1a2b3c4d"]
        );
        assert_eq!(
            p[2],
            [
                "gnome-terminal",
                "--working-directory=/r",
                "--",
                "/usr/local/bin/govrun",
                "attach",
                "1a2b3c4d"
            ]
        );
        assert_eq!(p[6][..3], ["wezterm", "start", "--"]);
        let only_kitty = |p: &str| p == "kitty";
        let p = plan(
            Os::Linux,
            &cmd(),
            Path::new("/r"),
            &env_with(&var, &only_kitty),
        );
        assert_eq!(
            p,
            vec![vec!["kitty", "/usr/local/bin/govrun", "attach", "1a2b3c4d"]]
        );
        let headless = |_: &str| None;
        assert!(
            plan(
                Os::Linux,
                &cmd(),
                Path::new("/r"),
                &env_with(&headless, &all)
            )
            .is_empty()
        );
    }

    #[test]
    fn windows_uses_wt_else_start() {
        let none = |_: &str| None;
        let all = |_: &str| true;
        let p = plan(
            Os::Windows,
            &cmd(),
            Path::new("C:/r"),
            &env_with(&none, &all),
        );
        assert_eq!(p[0][..5], ["wt.exe", "-w", "new", "-d", "C:/r"]);
        assert_eq!(p[1][..6], ["cmd", "/c", "start", "", "/D", "C:/r"]);
        let nothing = |_: &str| false;
        let p = plan(
            Os::Windows,
            &cmd(),
            Path::new("C:/r"),
            &env_with(&none, &nothing),
        );
        assert_eq!(p.len(), 1);
        assert_eq!(p[0][0], "cmd");
        for bad in ["a&b", "a;b", "a|b", "%PATH%", "a\"b", "a^b", "(x)", "a\nb"] {
            let mut c = cmd();
            c.push(bad.to_string());
            assert!(
                plan(Os::Windows, &c, Path::new("C:/r"), &env_with(&none, &all)).is_empty(),
                "{bad}"
            );
            assert!(
                plan(Os::Windows, &cmd(), Path::new(bad), &env_with(&none, &all)).is_empty(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_dry_run_records_and_never_spawns() {
        let s = Spawner::dry_run();
        let tmp = std::env::temp_dir();
        match s.open(&cmd(), &tmp) {
            Ok(o) => assert_eq!(s.recorded(), vec![o.argv]),
            // A macOS temp folder outside the allowlist: nothing opens.
            Err(u) => assert_eq!(u.command, "/usr/local/bin/govrun attach 1a2b3c4d"),
        }
        assert_eq!(s.requested(), vec![cmd()]);
        let u = Spawner::dry_run_unavailable()
            .open(&cmd(), &tmp)
            .unwrap_err();
        assert_eq!(u.command, "/usr/local/bin/govrun attach 1a2b3c4d");
        assert_eq!(paste_line(&["a b".into(), "c".into()]), "'a b' c");
    }
}
