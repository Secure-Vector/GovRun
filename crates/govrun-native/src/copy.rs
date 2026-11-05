//! Copying what the screen shows: `/copy`, `y` on a selected item, a
//! mouse drag. The text is assembled from the transcript as drawn
//! (secrets redacted, control characters replaced), then put on the
//! clipboard by the platform's own program (argv only, the text on
//! stdin, two seconds at most) or, failing that, by an OSC 52 sequence
//! the terminal may honour.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::pane::{Item, ToolRow, expanded_lines, shown};
use crate::slash::CopyArg;

/// The most text an OSC 52 sequence carries.
pub const OSC52_MAX: usize = 100_000;
/// How long a clipboard program may take.
const CLIP_TIMEOUT: Duration = Duration::from_secs(2);

/// One transcript item as plain text: what the screen shows, redacted.
pub fn item_text(item: &Item) -> Option<String> {
    // Line breaks survive: sanitising the whole text would turn each into
    // a replacement mark, and a multi-line answer would copy as one line.
    let clean = |s: &str| {
        govrun_core::secrets::redact(s)
            .0
            .split('\n')
            .map(govrun_tui::sanitize)
            .collect::<Vec<_>>()
            .join("\n")
    };
    Some(match item {
        Item::User(t) => format!("> {}", clean(t).replace('\n', "\n> ")),
        Item::Assistant(t) => clean(t).trim_end().to_string(),
        Item::Tool(r) => tool_text(r, false),
        Item::Note(_, t) | Item::Info(t) | Item::Muted(t) => clean(t),
        // Plain text has no transcript: the first screen at 78 columns.
        Item::Help { collapsed } => {
            clean(&crate::help_screen::first_screen(78, *collapsed).join("\n"))
        }
        Item::Card(title, rows) => {
            let mut s = clean(title);
            for r in rows {
                s.push('\n');
                s.push_str(&clean(r));
            }
            s
        }
        // The receipt copies as markdown: the same text the screen shows.
        Item::Receipt(r) => r.markdown().trim_end().to_string(),
    })
}

/// A tool row on one line (`bash · ls · allowed · exit 0`), with its
/// expanded lines under it when `expanded`.
pub fn tool_text(r: &ToolRow, expanded: bool) -> String {
    let subject = if r.subject.is_empty() {
        &r.summary
    } else {
        &r.subject
    };
    let mut line = format!("{} · {}", shown(&r.tool), shown(subject));
    if let Some(v) = &r.verdict {
        line.push_str(&format!(" · {}", shown(v)));
    }
    if !r.outcome.is_empty() {
        line.push_str(&format!(" · {}", shown(&r.outcome)));
    }
    for l in crate::pane::change_lines(r, expanded) {
        line.push_str("\n    ");
        line.push_str(&shown(&l));
    }
    if expanded {
        for l in expanded_lines(r) {
            line.push_str("\n    ");
            line.push_str(&shown(&l));
        }
    }
    line
}

/// The text `/copy` takes: the last answer, the n-th from the end, or
/// the whole transcript (user lines prefixed `> `, tool rows one line
/// each). `None` when there is no such answer.
pub fn transcript_text(items: &[Item], arg: CopyArg) -> Option<String> {
    match arg {
        CopyArg::All => {
            let parts: Vec<String> = items.iter().filter_map(item_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        // A receipt newer than the last answer is what `/copy` takes.
        CopyArg::Last => {
            let receipt = items.iter().rposition(|i| matches!(i, Item::Receipt(_)));
            let answer = items
                .iter()
                .rposition(|i| matches!(i, Item::Assistant(t) if !t.trim().is_empty()));
            match receipt {
                Some(r) if answer.is_none_or(|a| r > a) => item_text(&items[r]),
                _ => nth_answer(items, 1),
            }
        }
        CopyArg::Nth(n) => nth_answer(items, n),
    }
}

fn nth_answer(items: &[Item], n: usize) -> Option<String> {
    items
        .iter()
        .rev()
        .filter(|i| matches!(i, Item::Assistant(t) if !t.trim().is_empty()))
        .nth(n.checked_sub(1)?)
        .and_then(item_text)
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The OSC 52 sequence that sets the clipboard to `text` (at most
/// [`OSC52_MAX`] bytes of it, cut at a character boundary).
pub fn osc52(text: &str) -> String {
    let mut end = text.len().min(OSC52_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("\x1b]52;c;{}\x07", base64(&text.as_bytes()[..end]))
}

/// The clipboard programs to try on `os` (`std::env::consts::OS`), in
/// order.
pub fn programs(os: &str) -> Vec<Vec<&'static str>> {
    match os {
        "macos" => vec![vec!["pbcopy"]],
        "windows" => vec![vec!["clip.exe"]],
        _ => vec![
            vec!["wl-copy"],
            vec!["xclip", "-selection", "clipboard"],
            vec!["xsel", "-ib"],
        ],
    }
}

/// How a copy went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    /// A clipboard program took it.
    Program,
    /// Sent to the terminal as OSC 52.
    Terminal,
}

/// What the clipboard needs from the outside world: a seam for tests.
pub trait ClipboardIo {
    /// True when `program` is installed.
    fn exists(&mut self, program: &str) -> bool;
    /// Runs `argv` with `text` on stdin; true when it exited 0 in time.
    fn run(&mut self, argv: &[&str], text: &str) -> bool;
    /// Writes an escape sequence to the terminal.
    fn terminal(&mut self, seq: &str) -> bool;
    /// The png on the clipboard (Ctrl+V), or why there is none. A reader
    /// that cannot read images (a test's) has none.
    fn read_image(&mut self, _os: &str) -> Result<Vec<u8>, String> {
        Err("no image on the clipboard".to_string())
    }
}

/// Copies `text`: the first platform program that works, else OSC 52.
/// `osc_after_failure`: whether a program that exists but fails still
/// falls back to OSC 52 (not under a launcher tile or an attached
/// screen, whose terminal is not the user's).
pub fn copy_with(
    io: &mut dyn ClipboardIo,
    os: &str,
    text: &str,
    osc_after_failure: bool,
) -> Result<Copied, String> {
    let mut any = false;
    for argv in programs(os) {
        if !io.exists(argv[0]) {
            continue;
        }
        any = true;
        if io.run(&argv, text) {
            return Ok(Copied::Program);
        }
    }
    if (!any || osc_after_failure) && io.terminal(&osc52(text)) {
        return Ok(Copied::Terminal);
    }
    Err(if any {
        "the clipboard program failed".into()
    } else {
        "no clipboard program found".into()
    })
}

/// The real clipboard.
pub struct SystemClipboard;

impl ClipboardIo for SystemClipboard {
    fn exists(&mut self, program: &str) -> bool {
        let Some(path) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path).any(|d| d.is_absolute() && d.join(program).is_file())
    }

    fn run(&mut self, argv: &[&str], text: &str) -> bool {
        let spawning = govrun_core::spawnlock::spawning();
        let spawned = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        drop(spawning);
        let Ok(mut child) = spawned else {
            return false;
        };
        // The limit covers the write too: it runs on its own thread, and a
        // program that never reads is killed at the limit, ending it.
        let until = Instant::now() + CLIP_TIMEOUT;
        if let Some(mut stdin) = child.stdin.take() {
            let bytes = text.as_bytes().to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        loop {
            match child.try_wait() {
                Ok(Some(s)) => return s.success(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    fn read_image(&mut self, os: &str) -> Result<Vec<u8>, String> {
        use crate::attach::{CLIP_READ_TIMEOUT, clipboard_programs, decode_clip, run_capture};
        let mut why = "no clipboard program found".to_string();
        for (argv, how) in clipboard_programs(os) {
            if !self.exists(argv[0]) {
                continue;
            }
            match run_capture(&argv, CLIP_READ_TIMEOUT) {
                Ok(out) => match decode_clip(&out, how) {
                    Some(bytes) => return Ok(bytes),
                    None => why = "no image on the clipboard".to_string(),
                },
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    fn terminal(&mut self, seq: &str) -> bool {
        let mut out = std::io::stdout();
        out.write_all(seq.as_bytes())
            .and_then(|_| out.flush())
            .is_ok()
    }
}

/// The Info line after a copy of `text`.
pub fn copied_line(text: &str, r: &Result<Copied, String>) -> String {
    let n = text.chars().count();
    match r {
        Ok(Copied::Program) => format!("copied {} characters", group(n)),
        Ok(Copied::Terminal) => format!(
            "copied {} characters through the terminal (not every terminal supports it)",
            group(n)
        ),
        Err(e) => format!("not copied: {e}"),
    }
}

/// True for a copy that worked (`copied …`): a notice, not a transcript
/// line. A failure (`not copied: …`) stays in the transcript.
pub fn is_copy_result(line: &str) -> bool {
    line.starts_with("copied ")
}

/// `1 240`: thousands set apart by a space.
fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Item> {
        vec![
            Item::User("fix it".into()),
            Item::Assistant("first answer".into()),
            Item::Tool(ToolRow {
                tool: "bash".into(),
                summary: "bash · ls".into(),
                verdict: Some("allowed".into()),
                outcome: "exit 0".into(),
                call_id: "c1".into(),
                expanded: false,
                bytes: 0,
                subject: String::new(),
                asked: false,
                scored: false,
                waiting: false,
                started: None,
                took: None,
                change: None,
                image: false,
            }),
            Item::Assistant(
                "second answer sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            ),
        ]
    }

    #[test]
    fn copy_keeps_the_original_markdown() {
        let md = "## Plan\n- **one**\n```\ncode\n```";
        let it = vec![Item::Assistant(md.into())];
        assert_eq!(item_text(&it[0]).as_deref(), Some(md));
        assert_eq!(transcript_text(&it, CopyArg::Last).as_deref(), Some(md));
    }

    #[test]
    fn last_nth_and_all_are_assembled_from_the_transcript() {
        let it = items();
        let last = transcript_text(&it, CopyArg::Last).unwrap();
        assert!(last.starts_with("second answer"));
        assert!(
            !last.contains("AAAAAAAAAAAAAAAAAAAA"),
            "a secret was copied: {last}"
        );
        assert_eq!(
            transcript_text(&it, CopyArg::Nth(2)).as_deref(),
            Some("first answer")
        );
        assert_eq!(transcript_text(&it, CopyArg::Nth(3)), None);
        let all = transcript_text(&it, CopyArg::All).unwrap();
        assert!(
            all.starts_with("> fix it\n\nfirst answer\n\nbash · bash · ls · allowed · exit 0"),
            "{all}"
        );
        assert!(transcript_text(&[], CopyArg::All).is_none());
    }

    #[test]
    fn osc52_is_base64_and_capped() {
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        assert_eq!(base64(b"hi!"), "aGkh");
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
        let big = "é".repeat(OSC52_MAX);
        let seq = osc52(&big);
        let body = seq
            .trim_start_matches("\x1b]52;c;")
            .trim_end_matches('\x07');
        assert!(body.len() <= OSC52_MAX.div_ceil(3) * 4);
    }

    struct Dry {
        installed: Vec<&'static str>,
        works: bool,
        ran: Vec<String>,
        osc: Option<String>,
    }

    impl ClipboardIo for Dry {
        fn exists(&mut self, p: &str) -> bool {
            self.installed.contains(&p)
        }
        fn run(&mut self, argv: &[&str], _text: &str) -> bool {
            self.ran.push(argv.join(" "));
            self.works
        }
        fn terminal(&mut self, seq: &str) -> bool {
            self.osc = Some(seq.to_string());
            true
        }
    }

    #[test]
    fn the_platform_program_is_chosen_per_os_then_osc52() {
        let mut d = Dry {
            installed: vec!["pbcopy"],
            works: true,
            ran: vec![],
            osc: None,
        };
        assert_eq!(copy_with(&mut d, "macos", "x", true), Ok(Copied::Program));
        assert_eq!(d.ran, vec!["pbcopy"]);

        let mut d = Dry {
            installed: vec!["xclip", "xsel"],
            works: true,
            ran: vec![],
            osc: None,
        };
        assert_eq!(copy_with(&mut d, "linux", "x", true), Ok(Copied::Program));
        assert_eq!(d.ran, vec!["xclip -selection clipboard"]);

        let mut d = Dry {
            installed: vec!["clip.exe"],
            works: false,
            ran: vec![],
            osc: None,
        };
        assert_eq!(
            copy_with(&mut d, "windows", "x", true),
            Ok(Copied::Terminal)
        );
        assert!(d.osc.is_some());

        // Hosted: a program that exists but fails does not fall back.
        let mut d = Dry {
            installed: vec!["wl-copy"],
            works: false,
            ran: vec![],
            osc: None,
        };
        assert!(copy_with(&mut d, "linux", "x", false).is_err());
        assert!(d.osc.is_none());
        // Hosted with no program at all: OSC 52.
        let mut d = Dry {
            installed: vec![],
            works: false,
            ran: vec![],
            osc: None,
        };
        assert_eq!(copy_with(&mut d, "linux", "x", false), Ok(Copied::Terminal));
    }

    #[test]
    fn the_line_counts_characters() {
        assert_eq!(
            copied_line(&"a".repeat(1240), &Ok(Copied::Program)),
            "copied 1 240 characters"
        );
        assert_eq!(
            copied_line("ab", &Ok(Copied::Program)),
            "copied 2 characters"
        );
    }

    #[test]
    fn only_a_copy_that_worked_is_a_notice() {
        assert!(is_copy_result(&copied_line("ab", &Ok(Copied::Program))));
        assert!(is_copy_result(&copied_line("ab", &Ok(Copied::Terminal))));
        assert!(!is_copy_result(&copied_line(
            "ab",
            &Err("no clipboard program found".into())
        )));
        assert!(!is_copy_result("nothing to copy yet"));
    }
}
