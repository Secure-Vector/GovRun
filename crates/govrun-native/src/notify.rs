//! The bell and the desktop notification when a turn ends or an approval
//! waits, so a developer who switched windows comes back. Off inside a
//! SecureVector app tile (the app notifies), in a `--child` and in a
//! queue run. A body carries only fixed words and the workspace folder's
//! final path component: never a command, model text or a full path.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_core::config::NotifyConfig;
use govrun_mascot::{GUARDIAN_ASK_PNG, GUARDIAN_ICNS, GUARDIAN_PNG};

/// The notification's title.
pub const TITLE: &str = govrun_tui::brand::PRODUCT;
/// The words when a turn ends.
pub const TURN_FINISHED: &str = "turn finished";
/// The words when an approval waits.
pub const APPROVAL_WAITING: &str = "approval waiting";
/// The environment variable that turns both channels off when set to
/// `off` (an eval sandbox, a script), whatever `[notify]` says.
pub const NOTIFY_ENV: &str = "GOVRUN_NOTIFY";

/// The mascot as a PNG (Linux, Windows) in the notify folder: the teal
/// visor, a turn that ended.
pub const PNG_FILE: &str = "mascot.png";
/// The amber-visor mascot: an approval waiting.
pub const ASK_PNG_FILE: &str = "mascot-ask.png";
/// The mascot as an icon file (the macOS applet's icon) in the notify folder.
pub const ICNS_FILE: &str = "mascot.icns";
/// The terminal app a click on a macOS notice brings forward, one name.
pub const FRONT_FILE: &str = "front.txt";
/// The applet's generated script, kept to tell when the bundle is stale.
pub const SCRIPT_FILE: &str = "notifier.applescript";
/// The terminal a click brings forward when nothing better is known.
pub const DEFAULT_FRONT: &str = "Terminal";

/// `TERM_PROGRAM` values and the app a click on a macOS notice activates.
pub const FRONT_APPS: &[(&str, &str)] = &[
    ("Apple_Terminal", "Terminal"),
    ("iTerm.app", "iTerm2"),
    ("vscode", "Visual Studio Code"),
    ("WezTerm", "WezTerm"),
    ("ghostty", "Ghostty"),
    ("Alacritty", "Alacritty"),
    ("kitty", "kitty"),
    ("Hyper", "Hyper"),
];

/// The Windows toast's sender: PowerShell's own app id, so no
/// registration is needed.
const WINDOWS_TOAST_APP_ID: &str =
    "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";

/// `cfg` with [`NOTIFY_ENV`]'s value `value` applied: `off` silences the
/// bell and the desktop notification; anything else leaves `cfg` as is.
pub fn with_env(mut cfg: NotifyConfig, value: Option<&str>) -> NotifyConfig {
    if value.is_some_and(|v| v.trim().eq_ignore_ascii_case("off")) {
        cfg.bell = false;
        cfg.desktop = false;
    }
    cfg
}

/// The one-line state `govrun config notify` and `/notify` print.
pub fn state_line(cfg: &NotifyConfig) -> String {
    let word = |on: bool| if on { "on" } else { "off" };
    match (cfg.bell, cfg.desktop) {
        (true, true) => "notify: on".to_string(),
        (false, false) => "notify: off".to_string(),
        (b, d) => format!("notify: bell {}, desktop {}", word(b), word(d)),
    }
}

/// `text` with `[notify] bell` and `desktop` both set to `on`, edited in
/// place: comments, order and every other key and section are kept.
/// Text that does not parse is an error.
pub fn set_notify_keys(text: &str, on: bool) -> Result<String, String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        e.to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    if !doc.contains_key("notify") {
        doc.insert("notify", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let Some(t) = doc["notify"].as_table_like_mut() else {
        return Err("`notify` is not a table".to_string());
    };
    t.insert("bell", toml_edit::value(on));
    t.insert("desktop", toml_edit::value(on));
    Ok(doc.to_string())
}

/// Saves [`set_notify_keys`] into the user config at `path`: a missing
/// file is created, an unreadable or unparsable one is never overwritten.
pub fn save(path: &Path, on: bool) -> Result<(), String> {
    let text = crate::setup::read_optional(path)?.unwrap_or_default();
    let out = set_notify_keys(&text, on).map_err(|e| {
        format!(
            "{}: {e} (fix it or remove it; nothing was written)",
            path.display()
        )
    })?;
    crate::setup::write_atomic(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

/// At most one desktop notification in this span; the bell is unlimited.
pub const DESKTOP_GAP: Duration = Duration::from_secs(2);

/// What a desktop notice is about: its icon's visor colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Teal: a turn ended.
    TurnFinished,
    /// Amber: an approval waits.
    ApprovalWaiting,
}

/// Where a ring goes.
pub trait Notifier: Send {
    fn bell(&mut self);
    fn desktop(&mut self, title: &str, body: &str);
    /// [`Notifier::desktop`] with the icon for `notice` where a notice
    /// carries its own (Linux, Windows; macOS shows the applet's).
    fn desktop_for(&mut self, title: &str, body: &str, _notice: Notice) {
        self.desktop(title, body);
    }
}

/// The mascot files and the macOS applet a desktop notice uses; `None`
/// where a file could not be written (the notice goes without it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IconFiles {
    pub png: Option<PathBuf>,
    /// The approval notice's PNG.
    pub ask_png: Option<PathBuf>,
    pub icns: Option<PathBuf>,
    /// The macOS applet bundle; `None` falls back to `osascript`.
    pub bundle: Option<PathBuf>,
}

/// Where GovRun keeps the notification files: `<data dir>/notify`.
pub fn notify_dir() -> Option<PathBuf> {
    govrun_core::paths::data_dir().map(|d| d.join("notify"))
}

/// The applet bundle's folder name.
pub fn bundle_name() -> String {
    format!("{} Notifier.app", govrun_tui::brand::PRODUCT)
}

/// Writes `bytes` to `path` (mode 0644) unless a regular file of the same
/// length is there already. A symlink in its place is refused. True when
/// it wrote.
fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if m.file_type().is_symlink() {
            return Err(std::io::Error::other("a symlink is in the way"));
        }
        if m.is_file() && m.len() == bytes.len() as u64 {
            return Ok(false);
        }
    }
    write_0644(path, bytes)?;
    Ok(true)
}

/// Writes `bytes` to `path`, readable by all, writable by the owner.
fn write_0644(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::other("a symlink is in the way"));
    }
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// Writes the mascot PNG and icns into `dir` once (again only when the
/// embedded bytes changed length). The bundle is not built here.
pub fn write_icons(dir: &Path) -> IconFiles {
    if std::fs::create_dir_all(dir).is_err() {
        return IconFiles::default();
    }
    let put = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        write_if_changed(&p, bytes).ok().map(|_| p)
    };
    IconFiles {
        png: put(PNG_FILE, GUARDIAN_PNG),
        ask_png: put(ASK_PNG_FILE, GUARDIAN_ASK_PNG),
        icns: put(ICNS_FILE, GUARDIAN_ICNS),
        bundle: None,
    }
}

/// The app a click on a macOS notice brings forward, from `TERM_PROGRAM`.
pub fn front_app(term_program: Option<&str>) -> &'static str {
    term_program
        .and_then(|t| FRONT_APPS.iter().find(|(k, _)| *k == t.trim()))
        .map_or(DEFAULT_FRONT, |(_, app)| app)
}

/// Writes `front.txt` in `dir` with `app` when it says something else.
fn write_front(dir: &Path, app: &str) {
    let p = dir.join(FRONT_FILE);
    let line = format!("{app}\n");
    if std::fs::read_to_string(&p).ok().as_deref() != Some(line.as_str()) {
        let _ = write_0644(&p, line.as_bytes());
    }
}

/// The macOS applet's AppleScript. With a title and a body it posts the
/// notice; launched with none (a click on the notice) it reads the app
/// name in `front` and activates it when it is one of [`FRONT_APPS`],
/// else [`DEFAULT_FRONT`]. Every text in it is escaped here.
pub fn click_script(front: &Path) -> String {
    let mut known: Vec<String> = vec![format!("\"{}\"", applescript_text(DEFAULT_FRONT))];
    for (_, app) in FRONT_APPS {
        let q = format!("\"{}\"", applescript_text(app));
        if !known.contains(&q) {
            known.push(q);
        }
    }
    let fallback = applescript_text(DEFAULT_FRONT);
    format!(
        "on run argv\n\
         \tset n to 0\n\
         \ttry\n\
         \t\tset n to count of argv\n\
         \tend try\n\
         \tif n is 2 then\n\
         \t\tdisplay notification (item 2 of argv) with title (item 1 of argv)\n\
         \telse\n\
         \t\tset appName to \"{fallback}\"\n\
         \t\ttry\n\
         \t\t\tset appName to paragraph 1 of (read POSIX file \"{path}\")\n\
         \t\tend try\n\
         \t\tif appName is not in {{{known}}} then set appName to \"{fallback}\"\n\
         \t\ttry\n\
         \t\t\ttell application appName to activate\n\
         \t\ton error\n\
         \t\t\ttell application \"{fallback}\" to activate\n\
         \t\tend try\n\
         \tend if\n\
         end run\n",
        path = applescript_text(&front.to_string_lossy()),
        known = known.join(", "),
    )
}

/// The applet bundle in `dir`, built with `osacompile` when missing, when
/// its icon differs from the embedded one or when its script changed.
#[cfg(target_os = "macos")]
pub fn ensure_bundle(dir: &Path) -> Result<PathBuf, String> {
    ensure_bundle_with(dir, GUARDIAN_ICNS, &|script: &Path, out: &Path| {
        let ok = Command::new("osacompile")
            .arg("-o")
            .arg(out)
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("osacompile: {e}"))?
            .success();
        if ok {
            Ok(())
        } else {
            Err("osacompile failed".to_string())
        }
    })
}

/// [`ensure_bundle`] with the compile step given (`compile(script, out)`).
#[cfg(any(target_os = "macos", test))]
pub fn ensure_bundle_with(
    dir: &Path,
    icns: &[u8],
    compile: &dyn Fn(&Path, &Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let bundle = dir.join(bundle_name());
    let applet = bundle.join("Contents").join("MacOS").join("applet");
    let resources = bundle.join("Contents").join("Resources");
    let icon = resources.join("applet.icns");
    let script_path = dir.join(SCRIPT_FILE);
    let script = click_script(&dir.join(FRONT_FILE));
    let fresh = applet.is_file()
        && std::fs::metadata(&icon).is_ok_and(|m| m.len() == icns.len() as u64)
        && std::fs::read_to_string(&script_path).ok().as_deref() == Some(script.as_str());
    if fresh {
        return Ok(bundle);
    }
    let fail = |what: &str, e: std::io::Error| format!("{what}: {e}");
    std::fs::create_dir_all(dir).map_err(|e| fail("notify folder", e))?;
    write_0644(&script_path, script.as_bytes()).map_err(|e| fail("applet script", e))?;
    match std::fs::symlink_metadata(&bundle) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&bundle),
        Ok(_) => std::fs::remove_file(&bundle),
        Err(_) => Ok(()),
    }
    .map_err(|e| fail("old applet", e))?;
    compile(&script_path, &bundle)?;
    std::fs::create_dir_all(&resources).map_err(|e| fail("applet resources", e))?;
    write_0644(&icon, icns).map_err(|e| fail("applet icon", e))?;
    if applet.is_file() {
        Ok(bundle)
    } else {
        Err("the applet was not built".to_string())
    }
}

/// The bell on stdout and the platform's desktop notification, with the
/// mascot as its icon. The files it needs are written on the first notice,
/// off the screen's thread.
#[derive(Default)]
pub struct TerminalNotifier {
    /// `<data dir>/notify`; `None` posts without an icon.
    dir: Option<PathBuf>,
    /// The files, once prepared.
    icons: Arc<Mutex<Option<IconFiles>>>,
}

impl TerminalNotifier {
    pub fn new() -> TerminalNotifier {
        TerminalNotifier {
            dir: notify_dir(),
            icons: Arc::default(),
        }
    }
}

/// `icons` with the PNG for `notice`: the amber one while an approval
/// waits (when it was written), else the teal one.
pub fn icons_for(icons: IconFiles, notice: Notice) -> IconFiles {
    match (&icons.ask_png, notice) {
        (Some(ask), Notice::ApprovalWaiting) => IconFiles {
            png: Some(ask.clone()),
            ..icons
        },
        _ => icons,
    }
}

/// The icon files in `dir`, prepared once per session.
fn prepared(dir: Option<&Path>, cache: &Mutex<Option<IconFiles>>) -> IconFiles {
    let Ok(mut slot) = cache.lock() else {
        return IconFiles::default();
    };
    if let Some(icons) = slot.as_ref() {
        return icons.clone();
    }
    let icons = match dir {
        None => IconFiles::default(),
        #[cfg(target_os = "macos")]
        Some(d) => IconFiles {
            bundle: ensure_bundle(d).ok(),
            ..write_icons(d)
        },
        #[cfg(not(target_os = "macos"))]
        Some(d) => write_icons(d),
    };
    *slot = Some(icons.clone());
    icons
}

impl Notifier for TerminalNotifier {
    fn bell(&mut self) {
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x07");
        let _ = out.flush();
    }

    fn desktop(&mut self, title: &str, body: &str) {
        self.desktop_for(title, body, Notice::TurnFinished);
    }

    fn desktop_for(&mut self, title: &str, body: &str, notice: Notice) {
        let (dir, cache) = (self.dir.clone(), self.icons.clone());
        let (title, body) = (title.to_string(), body.to_string());
        // Off the screen's thread: the first notice may build the applet.
        std::thread::spawn(move || {
            let icons = icons_for(prepared(dir.as_deref(), &cache), notice);
            if let (Some(d), true) = (dir.as_deref(), icons.bundle.is_some()) {
                write_front(d, front_app(std::env::var("TERM_PROGRAM").ok().as_deref()));
            }
            let Some((program, args)) =
                desktop_command(std::env::consts::OS, &title, &body, &icons)
            else {
                return;
            };
            let mut cmd = Command::new(program);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            // No input, no output, never blocks the screen; reaped here
            // so no zombie is left.
            if let Ok(mut child) = cmd.spawn() {
                let _ = child.wait();
            }
        });
    }
}

/// The program and its arguments for a desktop notification on `os`
/// (`std::env::consts::OS`) with the mascot in `icons`; `None` where there
/// is no desktop channel. The arguments are built here, never through a
/// shell.
pub fn desktop_command(
    os: &str,
    title: &str,
    body: &str,
    icons: &IconFiles,
) -> Option<(String, Vec<String>)> {
    match os {
        "macos" => Some(match &icons.bundle {
            Some(b) => (
                b.join("Contents")
                    .join("MacOS")
                    .join("applet")
                    .to_string_lossy()
                    .into_owned(),
                vec![plain(title), plain(body)],
            ),
            None => (
                "osascript".to_string(),
                vec![
                    "-e".to_string(),
                    format!(
                        "display notification \"{}\" with title \"{}\"",
                        applescript_text(body),
                        applescript_text(title)
                    ),
                ],
            ),
        }),
        "linux" => {
            let mut args = vec!["-a".to_string(), govrun_tui::brand::PRODUCT.to_string()];
            if let Some(png) = &icons.png {
                args.push("-i".to_string());
                args.push(png.to_string_lossy().into_owned());
            }
            args.push(plain(title));
            args.push(plain(body));
            Some(("notify-send".to_string(), args))
        }
        "windows" => {
            let script = windows_toast_script(title, body, icons.png.as_deref());
            let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
            use base64::Engine as _;
            Some((
                "powershell.exe".to_string(),
                vec![
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-WindowStyle".to_string(),
                    "Hidden".to_string(),
                    "-EncodedCommand".to_string(),
                    base64::engine::general_purpose::STANDARD.encode(utf16),
                ],
            ))
        }
        _ => None,
    }
}

/// The PowerShell that shows a Windows toast with `title`, `body` and the
/// mascot at `png`. Every text is XML-escaped (non-ASCII as character
/// references, so no quote PowerShell knows survives), then the XML sits
/// in a single-quoted string with `'` doubled.
pub fn windows_toast_script(title: &str, body: &str, png: Option<&Path>) -> String {
    let image = png
        .map(|p| {
            let url = format!(
                "file:///{}",
                p.to_string_lossy()
                    .replace('\\', "/")
                    .trim_start_matches('/')
                    .replace(' ', "%20")
            );
            format!(
                "<image placement=\"appLogoOverride\" src=\"{}\"/>",
                xml_text(&url)
            )
        })
        .unwrap_or_default();
    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\">{image}<text>{}</text><text>{}</text></binding></visual></toast>",
        xml_text(title),
        xml_text(body)
    );
    format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null\n\
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null\n\
         $x = New-Object Windows.Data.Xml.Dom.XmlDocument\n\
         $x.LoadXml({})\n\
         $t = New-Object Windows.UI.Notifications.ToastNotification $x\n\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier({}).Show($t)\n",
        ps_quoted(&xml),
        ps_quoted(WINDOWS_TOAST_APP_ID)
    )
}

/// `s` as XML text or attribute value: control characters dropped, the
/// five markup characters escaped, anything outside ASCII as `&#x..;`.
fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in plain(s).chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_ascii() => out.push(c),
            c => out.push_str(&format!("&#x{:X};", c as u32)),
        }
    }
    out
}

/// `s` as a PowerShell single-quoted string: `'` doubled.
fn ps_quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `s` without control characters.
fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// `s` inside an AppleScript string literal: `\` and `"` escaped.
fn applescript_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in plain(s).chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A notification's body: the fixed words and the folder's name.
pub fn body(words: &str, folder: &str) -> String {
    if folder.is_empty() {
        words.to_string()
    } else {
        format!("{words} · {}", plain(folder))
    }
}

/// The final path component of `workspace` (empty when it has none).
pub fn folder_name(workspace: &std::path::Path) -> String {
    workspace
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// The harness side: the settings, the notifier and the rate limit.
pub struct Notify {
    cfg: NotifyConfig,
    /// `None`: nothing notifies.
    notifier: Option<Box<dyn Notifier>>,
    last_desktop: Option<Instant>,
    folder: String,
}

impl Notify {
    pub fn new(cfg: NotifyConfig, notifier: Option<Box<dyn Notifier>>, folder: &str) -> Notify {
        Notify {
            cfg,
            notifier,
            last_desktop: None,
            folder: folder.to_string(),
        }
    }

    /// Nothing notifies.
    pub fn off() -> Notify {
        Notify::new(NotifyConfig::default(), None, "")
    }

    /// The bell and desktop settings in force.
    pub fn config(&self) -> &NotifyConfig {
        &self.cfg
    }

    /// `/notify on|off`: both channels on or off for the rest of the session.
    pub fn set_on(&mut self, on: bool) {
        self.cfg.bell = on;
        self.cfg.desktop = on;
    }

    /// A turn that ran `ran` ended at `now`: rings when it ran at least
    /// `after_seconds`.
    pub fn turn_done(&mut self, ran: Duration, now: Instant) {
        if ran >= Duration::from_secs(u64::from(self.cfg.after_seconds)) {
            self.ring(TURN_FINISHED, Notice::TurnFinished, now);
        }
    }

    /// A new ask waits at `now`.
    pub fn ask_waiting(&mut self, now: Instant) {
        self.ring(APPROVAL_WAITING, Notice::ApprovalWaiting, now);
    }

    fn ring(&mut self, words: &str, notice: Notice, now: Instant) {
        let Some(n) = self.notifier.as_mut() else {
            return;
        };
        if self.cfg.bell {
            n.bell();
        }
        let due = self
            .last_desktop
            .is_none_or(|t| now.saturating_duration_since(t) >= DESKTOP_GAP);
        if self.cfg.desktop && due {
            self.last_desktop = Some(now);
            n.desktop_for(TITLE, &body(words, &self.folder), notice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Recording(Arc<Mutex<Vec<String>>>);

    impl Notifier for Recording {
        fn bell(&mut self) {
            self.0.lock().unwrap().push("bell".to_string());
        }
        fn desktop(&mut self, title: &str, body: &str) {
            self.0.lock().unwrap().push(format!("{title}: {body}"));
        }
    }

    #[test]
    fn govrun_notify_off_silences_both_channels() {
        let on = NotifyConfig::default();
        let off = with_env(on.clone(), Some("off"));
        assert!(!off.bell && !off.desktop);
        assert_eq!(off.after_seconds, on.after_seconds);
        assert!(!with_env(on.clone(), Some(" OFF ")).desktop);
        assert_eq!(with_env(on.clone(), None), on);
        assert_eq!(with_env(on.clone(), Some("on")), on);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut n = Notify::new(off, Some(Box::new(Recording(log.clone()))), "repo");
        n.ask_waiting(Instant::now());
        n.turn_done(Duration::from_secs(60), Instant::now());
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn each_notice_carries_its_own_icon() {
        struct Kinds(Arc<Mutex<Vec<Notice>>>);
        impl Notifier for Kinds {
            fn bell(&mut self) {}
            fn desktop(&mut self, _: &str, _: &str) {}
            fn desktop_for(&mut self, _: &str, _: &str, notice: Notice) {
                self.0.lock().unwrap().push(notice);
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let cfg = NotifyConfig {
            after_seconds: 0,
            ..NotifyConfig::default()
        };
        let mut n = Notify::new(cfg, Some(Box::new(Kinds(log.clone()))), "repo");
        let t0 = Instant::now();
        n.ask_waiting(t0);
        n.turn_done(Duration::ZERO, t0 + Duration::from_secs(3));
        assert_eq!(
            *log.lock().unwrap(),
            [Notice::ApprovalWaiting, Notice::TurnFinished]
        );
        let files = IconFiles {
            png: Some("/d/mascot.png".into()),
            ask_png: Some("/d/mascot-ask.png".into()),
            ..IconFiles::default()
        };
        assert_eq!(
            icons_for(files.clone(), Notice::ApprovalWaiting).png,
            files.ask_png
        );
        assert_eq!(
            icons_for(files.clone(), Notice::TurnFinished).png,
            files.png
        );
        // Without the amber file the teal one stands in.
        let teal = IconFiles {
            ask_png: None,
            ..files.clone()
        };
        assert_eq!(icons_for(teal, Notice::ApprovalWaiting).png, files.png);
    }

    #[test]
    fn desktop_body_is_escaped_and_rate_limited() {
        let b = body(APPROVAL_WAITING, "my \"repo\\x\"\n");
        assert_eq!(b, "approval waiting · my \"repo\\x\"");
        let none = IconFiles::default();
        let (program, args) = desktop_command("macos", TITLE, &b, &none).unwrap();
        assert_eq!(program, "osascript");
        assert_eq!(
            args,
            vec![
                "-e".to_string(),
                "display notification \"approval waiting · my \\\"repo\\\\x\\\"\" with title \"GovRun\""
                    .to_string()
            ]
        );
        assert!(desktop_command("freebsd", TITLE, &b, &none).is_none());
        assert_eq!(folder_name(std::path::Path::new("/a/b/repo")), "repo");

        let log = Arc::new(Mutex::new(Vec::new()));
        let cfg = NotifyConfig {
            after_seconds: 0,
            ..NotifyConfig::default()
        };
        let mut n = Notify::new(cfg, Some(Box::new(Recording(log.clone()))), "repo");
        let t0 = Instant::now();
        n.ask_waiting(t0);
        n.turn_done(Duration::ZERO, t0 + Duration::from_secs(1));
        n.ask_waiting(t0 + Duration::from_secs(3));
        let got = log.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                "bell",
                "GovRun: approval waiting · repo",
                "bell",
                "bell",
                "GovRun: approval waiting · repo",
            ]
        );
    }

    fn icons(dir: &str) -> IconFiles {
        let d = std::path::Path::new(dir);
        IconFiles {
            png: Some(d.join(PNG_FILE)),
            ask_png: Some(d.join(ASK_PNG_FILE)),
            icns: Some(d.join(ICNS_FILE)),
            bundle: Some(d.join(bundle_name())),
        }
    }

    // The expected paths are written with `/`, as they join on Unix.
    #[cfg(unix)]
    #[test]
    fn macos_posts_through_the_bundle_applet_and_falls_back_to_osascript() {
        let b = body(TURN_FINISHED, "repo");
        let (program, args) =
            desktop_command("macos", TITLE, &b, &icons("/d/govrun/notify")).unwrap();
        assert_eq!(
            program,
            "/d/govrun/notify/GovRun Notifier.app/Contents/MacOS/applet"
        );
        assert_eq!(
            args,
            vec!["GovRun".to_string(), "turn finished · repo".to_string()]
        );
        let no_bundle = IconFiles {
            bundle: None,
            ..icons("/d")
        };
        let (program, args) = desktop_command("macos", TITLE, &b, &no_bundle).unwrap();
        assert_eq!(program, "osascript");
        assert_eq!(args[0], "-e");
        assert!(args[1].starts_with("display notification \"turn finished"));
    }

    // The expected paths are written with `/`, as they join on Unix.
    #[cfg(unix)]
    #[test]
    fn linux_passes_the_mascot_icon_and_app_name() {
        let b = body(APPROVAL_WAITING, "repo\n");
        let (program, args) =
            desktop_command("linux", TITLE, &b, &icons("/h/.local/share/govrun/notify")).unwrap();
        assert_eq!(program, "notify-send");
        assert_eq!(
            args,
            vec![
                "-a",
                "GovRun",
                "-i",
                "/h/.local/share/govrun/notify/mascot.png",
                "GovRun",
                "approval waiting · repo",
            ]
        );
        let (_, args) = desktop_command("linux", TITLE, &b, &IconFiles::default()).unwrap();
        assert_eq!(
            args,
            vec!["-a", "GovRun", "GovRun", "approval waiting · repo"]
        );
    }

    #[test]
    fn windows_toast_script_escapes_xml_and_quotes_and_names_the_mascot() {
        let png = std::path::Path::new("D:\\Data\\o'b\\govrun\\notify\\mascot.png");
        let s = windows_toast_script(TITLE, "turn finished · a&b<c>\"d'e\u{2019}", Some(png));
        assert!(s.contains(
            "<image placement=\"appLogoOverride\" src=\"file:///D:/Data/o&apos;b/govrun/notify/mascot.png\"/>"
        ), "{s}");
        assert!(s.contains(
            "<text>GovRun</text><text>turn finished &#xB7; a&amp;b&lt;c&gt;&quot;d&apos;e&#x2019;</text>"
        ), "{s}");
        // The XML sits in one single-quoted string: no quote inside it.
        let load = s.lines().find(|l| l.starts_with("$x.LoadXml(")).unwrap();
        let inner = &load["$x.LoadXml('".len()..load.len() - "')".len()];
        assert!(!inner.contains('\''), "{load}");
        assert!(s.contains("CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe').Show($t)"));
        assert_eq!(ps_quoted("a'b"), "'a''b'");
        let (program, args) = desktop_command("windows", TITLE, "x", &icons("C:\\d")).unwrap();
        assert_eq!(program, "powershell.exe");
        assert_eq!(
            args[..5],
            [
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-EncodedCommand"
            ]
        );
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&args[5])
            .unwrap();
        let units: Vec<u16> = raw
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let decoded = String::from_utf16(&units).unwrap();
        assert!(decoded.contains("<text>x</text>"), "{decoded}");
        assert!(decoded.contains("file:///C:/d/mascot.png"), "{decoded}");
    }

    #[test]
    fn icon_files_are_written_once_with_the_embedded_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("notify");
        let got = write_icons(&dir);
        assert_eq!(got.png, Some(dir.join(PNG_FILE)));
        assert_eq!(got.icns, Some(dir.join(ICNS_FILE)));
        assert_eq!(std::fs::read(dir.join(PNG_FILE)).unwrap(), GUARDIAN_PNG);
        assert_eq!(got.ask_png, Some(dir.join(ASK_PNG_FILE)));
        assert_eq!(
            std::fs::read(dir.join(ASK_PNG_FILE)).unwrap(),
            GUARDIAN_ASK_PNG
        );
        assert_eq!(std::fs::read(dir.join(ICNS_FILE)).unwrap(), GUARDIAN_ICNS);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(PNG_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o644);
        }
        // Same length: left alone. Another length: written again.
        let same = vec![0u8; GUARDIAN_PNG.len()];
        std::fs::write(dir.join(PNG_FILE), &same).unwrap();
        write_icons(&dir);
        assert_eq!(std::fs::read(dir.join(PNG_FILE)).unwrap(), same);
        std::fs::write(dir.join(PNG_FILE), b"short").unwrap();
        write_icons(&dir);
        assert_eq!(std::fs::read(dir.join(PNG_FILE)).unwrap(), GUARDIAN_PNG);
    }

    #[test]
    fn the_bundle_is_rebuilt_when_the_icon_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let builds = std::cell::Cell::new(0);
        let compile = |script: &Path, out: &Path| -> Result<(), String> {
            builds.set(builds.get() + 1);
            assert!(
                std::fs::read_to_string(script)
                    .unwrap()
                    .starts_with("on run argv")
            );
            let macos = out.join("Contents").join("MacOS");
            std::fs::create_dir_all(&macos).unwrap();
            std::fs::create_dir_all(out.join("Contents").join("Resources")).unwrap();
            std::fs::write(macos.join("applet"), b"bin").unwrap();
            Ok(())
        };
        let b = ensure_bundle_with(&dir, b"icon-one", &compile).unwrap();
        assert_eq!(b, dir.join("GovRun Notifier.app"));
        assert_eq!(builds.get(), 1);
        let icon = b.join("Contents/Resources/applet.icns");
        assert_eq!(std::fs::read(&icon).unwrap(), b"icon-one");
        // Unchanged: not rebuilt.
        ensure_bundle_with(&dir, b"icon-one", &compile).unwrap();
        assert_eq!(builds.get(), 1);
        // Another icon: rebuilt, the new icon in place.
        ensure_bundle_with(&dir, b"icon-two-longer", &compile).unwrap();
        assert_eq!(builds.get(), 2);
        assert_eq!(std::fs::read(&icon).unwrap(), b"icon-two-longer");
        // A changed script (another data folder): rebuilt.
        std::fs::write(dir.join(SCRIPT_FILE), "old").unwrap();
        ensure_bundle_with(&dir, b"icon-two-longer", &compile).unwrap();
        assert_eq!(builds.get(), 3);
        // A failed compile is an error, never a half bundle used.
        let fails = |_: &Path, _: &Path| -> Result<(), String> { Err("no osacompile".into()) };
        std::fs::write(dir.join(SCRIPT_FILE), "old").unwrap();
        assert!(ensure_bundle_with(&dir, b"x", &fails).is_err());
    }

    #[test]
    fn macos_click_script_activates_the_terminal_named_in_front_txt() {
        let s = click_script(std::path::Path::new("/d/my \"data\"/notify/front.txt"));
        assert!(s.starts_with("on run argv\n"), "{s}");
        assert!(s.contains(
            "if n is 2 then\n\t\tdisplay notification (item 2 of argv) with title (item 1 of argv)"
        ));
        assert!(
            s.contains("read POSIX file \"/d/my \\\"data\\\"/notify/front.txt\""),
            "{s}"
        );
        assert!(s.contains(
            "if appName is not in {\"Terminal\", \"iTerm2\", \"Visual Studio Code\", \"WezTerm\", \"Ghostty\", \"Alacritty\", \"kitty\", \"Hyper\"} then set appName to \"Terminal\""
        ), "{s}");
        assert!(s.contains("tell application appName to activate"));
        assert!(s.contains("tell application \"Terminal\" to activate"));
        for (term, app) in [
            (Some("Apple_Terminal"), "Terminal"),
            (Some("iTerm.app"), "iTerm2"),
            (Some("vscode"), "Visual Studio Code"),
            (Some("WezTerm"), "WezTerm"),
            (Some("ghostty"), "Ghostty"),
            (Some("Alacritty"), "Alacritty"),
            (Some("kitty"), "kitty"),
            (Some("Hyper"), "Hyper"),
            (Some("tmux"), "Terminal"),
            (None, "Terminal"),
        ] {
            assert_eq!(front_app(term), app, "{term:?}");
        }
        let tmp = tempfile::tempdir().unwrap();
        write_front(tmp.path(), "kitty");
        write_front(tmp.path(), "Hyper");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(FRONT_FILE)).unwrap(),
            "Hyper\n"
        );
    }

    #[test]
    fn notify_keys_are_written_together_and_the_state_reads_back() {
        let out = set_notify_keys(
            "# mine\n[ui]\ntranscript = \"rows\"\n[notify]\nafter_seconds = 5\n",
            false,
        )
        .unwrap();
        assert!(
            out.starts_with("# mine\n[ui]\ntranscript = \"rows\"\n"),
            "{out}"
        );
        let cfg = govrun_core::config::notify_from(&out);
        assert!(!cfg.bell && !cfg.desktop);
        assert_eq!(cfg.after_seconds, 5);
        assert_eq!(state_line(&cfg), "notify: off");
        let on = govrun_core::config::notify_from(&set_notify_keys(&out, true).unwrap());
        assert_eq!(state_line(&on), "notify: on");
        let mixed = NotifyConfig {
            bell: false,
            ..NotifyConfig::default()
        };
        assert_eq!(state_line(&mixed), "notify: bell off, desktop on");
        assert!(set_notify_keys("[notify\n", true).is_err());
        assert!(set_notify_keys("notify = 3\n", true).is_err());
    }
}
