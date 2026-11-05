//! Images the user attaches: `@image <path>` in a message, a bare path to
//! an image file sent alone (offered first), or Ctrl+V with an image on
//! the clipboard (saved under `.govrun/images/<session>/<n>.png`). Each is
//! read, brought under the caps ([`govrun_provider::images::prepare`]) and
//! shown as a chip above the input until the message is sent; the agent
//! then audits it (source `user`) and sends it with the message.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use govrun_provider::images::{self, Caps, Prepared};

use crate::copy::ClipboardIo as _;
use crate::observer::PaneEvent;

/// The word that names an attachment in a message.
pub const AT_IMAGE: &str = "@image";

/// How long a clipboard program may take.
pub const CLIP_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// The most bytes read from a clipboard program.
const CLIP_READ_MAX: usize = 64 * 1024 * 1024;

/// The largest file an attachment may be before it is read (the caps then
/// bring it under [`images::BYTES_MAX`]).
pub const FILE_MAX: u64 = 64 * 1024 * 1024;

/// One attachment waiting above the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    /// The file name the chip shows (`bug.png`).
    pub name: String,
    /// The path as the audit names it (workspace-relative inside it).
    pub shown: String,
    /// Bytes as sent.
    pub bytes: usize,
    /// Estimated input tokens.
    pub tokens: u32,
    pub prepared: Prepared,
}

impl Chip {
    /// `▣ bug.png · 412 KB · ~1.2k tok`.
    pub fn label(&self) -> String {
        format!(
            "{} {} · {} · {}",
            govrun_tui::glyph("▣", "[img]"),
            govrun_tui::sanitize(&self.name),
            images::size_label(self.bytes),
            images::tokens_label(self.tokens)
        )
    }
}

/// `text` without its `@image <path>` words, and the paths they named, in
/// order. A path in double quotes may hold spaces.
pub fn take_at_images(text: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some(i) = find_word(rest, AT_IMAGE) {
        out.push_str(&rest[..i]);
        let after = rest[i + AT_IMAGE.len()..].trim_start_matches([' ', '\t']);
        let (path, tail) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(end) => (&q[..end], &q[end + 1..]),
                None => (q, ""),
            }
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        if path.is_empty() {
            // `@image` with nothing after it stays as typed.
            out.push_str(AT_IMAGE);
            rest = &rest[i + AT_IMAGE.len()..];
            continue;
        }
        paths.push(path.to_string());
        rest = tail;
    }
    out.push_str(rest);
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = if text.contains('\n') {
        // Keep a multi-line message's lines; only the words go.
        out.lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string()
    } else {
        cleaned
    };
    (cleaned, paths)
}

/// The byte index of `word` standing as a word in `s`.
fn find_word(s: &str, word: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(k) = s[from..].find(word) {
        let i = from + k;
        let before_ok = i == 0 || s[..i].ends_with(char::is_whitespace);
        let after = &s[i + word.len()..];
        let after_ok = after.is_empty() || after.starts_with(char::is_whitespace);
        if before_ok && after_ok {
            return Some(i);
        }
        from = i + word.len();
    }
    None
}

/// `text` when it is a path to an image file alone (one line, an image
/// extension, the file there): the path to offer as an attachment.
pub fn bare_image_path(text: &str, workspace: &Path) -> Option<PathBuf> {
    let t = text.trim();
    let t = t
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(t);
    if t.is_empty() || t.contains('\n') || !images::image_extension(t) {
        return None;
    }
    let p = resolve(t, workspace);
    p.is_file().then_some(p)
}

/// `raw` as a path: `~/` from the home folder, a relative one from the
/// workspace.
pub fn resolve(raw: &str, workspace: &Path) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        workspace.join(p)
    }
}

/// True when `path` (made canonical where it exists) lies outside the
/// workspace.
pub fn outside(path: &Path, workspace: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    !canon(path).starts_with(canon(workspace))
}

/// The path as a chip and the audit name it: workspace-relative inside it,
/// else as given.
pub fn shown(path: &Path, workspace: &Path) -> String {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (c, w) = (canon(path), canon(workspace));
    c.strip_prefix(&w)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// Reads `path` and prepares it as a chip for a model on wire `api`.
pub fn chip(path: &Path, workspace: &Path, api: &str, caps: Caps) -> Result<Chip, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let bytes = read_capped(path).map_err(|e| format!("{name}: {e}"))?;
    chip_from_bytes(&name, shown(path, workspace), &bytes, api, caps)
}

/// The file at `path`, opened once: a regular file only (a FIFO, a device
/// or a folder is refused from the handle, without reading; on unix the
/// open never waits on a FIFO), at most [`FILE_MAX`] bytes, read through a
/// cap so a file that grows is refused too.
pub fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NONBLOCK);
    }
    let f = o.open(path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    let over = || format!("over {}", images::size_label(FILE_MAX as usize));
    if meta.len() > FILE_MAX {
        return Err(over());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.take(FILE_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(over());
    }
    Ok(bytes)
}

/// A chip from bytes already read (a clipboard image).
pub fn chip_from_bytes(
    name: &str,
    shown: String,
    bytes: &[u8],
    api: &str,
    caps: Caps,
) -> Result<Chip, String> {
    let prepared = images::prepare(bytes, caps).map_err(|e| format!("{name}: {e}"))?;
    Ok(Chip {
        name: name.to_string(),
        shown,
        bytes: prepared.image.data.len(),
        tokens: images::estimate_tokens(api, prepared.width, prepared.height),
        prepared,
    })
}

/// The argv that reads a png from the clipboard on `os`, and how its
/// output is written (raw bytes, `«data PNGf…»` hex, or base64).
pub fn clipboard_programs(os: &str) -> Vec<(Vec<&'static str>, ClipOut)> {
    match os {
        "macos" => vec![(
            vec!["osascript", "-e", "the clipboard as «class PNGf»"],
            ClipOut::AppleHex,
        )],
        "windows" => vec![(
            vec![
                "powershell",
                "-NoProfile",
                "-Command",
                "$i = Get-Clipboard -Format Image; if ($i) { $m = New-Object System.IO.MemoryStream; $i.Save($m, [System.Drawing.Imaging.ImageFormat]::Png); [Convert]::ToBase64String($m.ToArray()) }",
            ],
            ClipOut::Base64,
        )],
        _ => vec![
            (vec!["wl-paste", "--type", "image/png"], ClipOut::Raw),
            (
                vec!["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
                ClipOut::Raw,
            ),
        ],
    }
}

/// How a clipboard program writes the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipOut {
    Raw,
    /// `«data PNGf89504E47…»`.
    AppleHex,
    Base64,
}

/// The image bytes in a clipboard program's output.
pub fn decode_clip(out: &[u8], how: ClipOut) -> Option<Vec<u8>> {
    match how {
        ClipOut::Raw => (!out.is_empty()).then(|| out.to_vec()),
        ClipOut::AppleHex => {
            let text = std::str::from_utf8(out).ok()?.trim();
            let hex = text.strip_prefix("«data PNGf")?.strip_suffix('»')?;
            // Only ASCII hex digits, so the two-byte slices below never
            // fall inside a character.
            if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                .collect()
        }
        ClipOut::Base64 => {
            use base64::Engine as _;
            let text = std::str::from_utf8(out).ok()?.trim();
            if text.is_empty() {
                return None;
            }
            base64::engine::general_purpose::STANDARD.decode(text).ok()
        }
    }
}

/// Runs `argv` with no input and returns its output, killed at `limit`.
pub fn run_capture(argv: &[&str], limit: Duration) -> Result<Vec<u8>, String> {
    let spawning = govrun_core::spawnlock::spawning();
    let spawned = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    drop(spawning);
    let mut child = spawned.map_err(|_| format!("{} is not available", argv[0]))?;
    let mut stdout = child.stdout.take().ok_or("no output")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take(CLIP_READ_MAX as u64)
            .read_to_end(&mut buf);
        buf
    });
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => break,
            Ok(Some(_)) => return Err("no image on the clipboard".to_string()),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} took too long", argv[0]));
            }
        }
    }
    reader
        .join()
        .map_err(|_| "the clipboard could not be read".to_string())
}

/// Where the `n`th clipboard image of `session` is saved.
pub fn clip_path(workspace: &Path, session: &str, n: u32) -> PathBuf {
    workspace
        .join(".govrun")
        .join("images")
        .join(session)
        .join(format!("{n}.png"))
}

/// Whether the model in use takes images, its id and wire protocol, as
/// the loop last published them.
#[derive(Debug, Clone, Default)]
pub struct ModelImages(std::sync::Arc<std::sync::Mutex<(bool, String, String)>>);

impl ModelImages {
    /// Publishes `agent`'s model.
    pub fn publish(&self, agent: &govrun_agent::Agent) {
        if let Ok(mut m) = self.0.lock() {
            *m = (
                agent.takes_images(),
                agent.model().id.clone(),
                agent.model().api.name().to_string(),
            );
        }
    }

    /// Sets whether the model takes images (tests).
    #[cfg(test)]
    pub fn set_for_test(&self, vision: bool) {
        if let Ok(mut m) = self.0.lock() {
            m.0 = vision;
        }
    }

    /// (takes images, model id, wire protocol).
    pub fn get(&self) -> (bool, String, String) {
        self.0.lock().map(|m| m.clone()).unwrap_or_default()
    }
}

/// `@image` paths still to attach, the message that waits for them, and
/// the outside path an ask waits on.
#[derive(Debug, Clone, Default)]
pub struct AttachFlow {
    pub text: Option<String>,
    pub paths: std::collections::VecDeque<PathBuf>,
    pub asking: Option<PathBuf>,
    /// A path is being read off the UI thread; the flow waits for it.
    pub working: bool,
}

/// The ask id of an attachment outside the start folder.
pub const ATTACH_ASK: &str = "attach-image";

/// The line when nothing was on the clipboard to attach.
pub fn not_pasted(why: &str) -> String {
    format!("no image pasted: {why}")
}

/// What an attachment job off the UI thread hands back.
pub(crate) enum JobDone {
    /// A file read for the `@image` flow (or a confirmed bare path).
    File(Result<Chip, String>),
    /// The clipboard's image: the reader handed back, the bytes and the
    /// chip, or why there is none.
    Clip(
        Option<Box<dyn crate::copy::ClipboardIo + Send>>,
        Result<(Vec<u8>, Chip), String>,
    ),
}

/// The line when an image could not be decoded at all (a decoder panic).
const UNREADABLE: &str = "the image could not be read";

impl crate::Harness {
    /// Why an image cannot be attached now (images off, a text-only
    /// model), or `None`.
    fn attach_refusal(&self) -> Option<String> {
        if !self.image_cfg.enabled {
            return Some(govrun_tools::images::IMAGES_OFF.to_string());
        }
        let (vision, model, _) = self.model_images.get();
        (!vision).then(|| govrun_tools::images::text_only_line(&model))
    }

    /// Room for one more chip this turn (chips shown and jobs running).
    fn chip_room(&self) -> bool {
        self.pane.chips.len() + self.attach_jobs.len() < self.image_cfg.per_turn as usize
    }

    fn over_turn_notice(&mut self, shown: &str) {
        self.pane
            .apply(PaneEvent::Notice(govrun_agent::images::over_limit_line(
                shown,
                true,
                self.image_cfg.per_turn,
            )));
    }

    /// Runs `work` on the runtime's blocking pool, a panic caught as
    /// [`UNREADABLE`]; the answer comes back through [`Self::poll_attach`].
    fn spawn_attach_job(&mut self, work: impl FnOnce() -> JobDone + Send + 'static, clip: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.runtime.spawn_blocking(move || {
            let done =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| {
                    if clip {
                        JobDone::Clip(None, Err(UNREADABLE.to_string()))
                    } else {
                        JobDone::File(Err(UNREADABLE.to_string()))
                    }
                });
            let _ = tx.send(done);
        });
        self.attach_jobs.push(rx);
        self.awaiting += 1;
    }

    /// Takes in what finished attachment jobs found; true when one did.
    pub(crate) fn poll_attach(&mut self) -> bool {
        let mut done = Vec::new();
        self.attach_jobs.retain(|rx| match rx.try_recv() {
            Ok(d) => {
                done.push(d);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                done.push(JobDone::File(Err(UNREADABLE.to_string())));
                false
            }
        });
        let any = !done.is_empty();
        for d in done {
            self.awaiting = self.awaiting.saturating_sub(1);
            match d {
                JobDone::File(r) => {
                    match r {
                        Ok(c) => self.add_chip(c),
                        Err(e) => self.pane.apply(PaneEvent::Info(format!(
                            "image not attached: {}",
                            govrun_tui::sanitize(&e)
                        ))),
                    }
                    if let Some(f) = self.attach_flow.as_mut() {
                        f.working = false;
                    }
                    self.attach_continue();
                }
                JobDone::Clip(io, r) => {
                    if io.is_some() {
                        self.clipboard = io;
                    }
                    self.clip_done(r);
                }
            }
        }
        any
    }

    /// A message with `@image` words: the paths are attached first (an
    /// outside one asks once), then the rest of the message is sent with
    /// every chip. A message that was only `@image` words leaves the chips
    /// waiting for the next one. False when `text` names no image.
    pub(crate) fn submit_at_images(&mut self, text: &str) -> bool {
        let (rest, paths) = take_at_images(text);
        if paths.is_empty() {
            return false;
        }
        let paths = paths.iter().map(|p| resolve(p, &self.workspace)).collect();
        self.attach_flow = Some(AttachFlow {
            text: Some(rest),
            paths,
            asking: None,
            working: false,
        });
        self.attach_continue();
        true
    }

    /// Attaches the flow's paths in order, one job at a time, until one
    /// needs an ask; then, with none left, sends the waiting message.
    fn attach_continue(&mut self) {
        loop {
            let Some(flow) = self.attach_flow.as_mut() else {
                return;
            };
            if flow.working || flow.asking.is_some() {
                return;
            }
            let Some(path) = flow.paths.pop_front() else {
                break;
            };
            if let Some(why) = self.attach_refusal() {
                self.pane
                    .apply(PaneEvent::Info(format!("image not attached: {why}")));
                continue;
            }
            if outside(&path, &self.workspace) && !self.attach_allowed.contains(&path) {
                if let Some(f) = self.attach_flow.as_mut() {
                    f.asking = Some(path.clone());
                }
                self.pane.apply(PaneEvent::Ask(govrun_agent::AskView {
                    ask_id: ATTACH_ASK.to_string(),
                    subject: String::new(),
                    tool: "attach".to_string(),
                    summary: format!(
                        "attach · {}",
                        govrun_tui::sanitize(&path.display().to_string())
                    ),
                    reason: Some("outside the start folder · y attaches it".to_string()),
                    decision: None,
                }));
                return;
            }
            if self.attach_file(&path) {
                return;
            }
        }
        let text = self.attach_flow.take().and_then(|f| f.text);
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            self.submit_plain(&t);
        }
    }

    /// Answers the outside-folder ask; false when `ask_id` is not it.
    pub(crate) fn attach_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        if ask_id != ATTACH_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        let asking = self.attach_flow.as_mut().and_then(|f| f.asking.take());
        if let Some(path) = asking {
            if allow {
                self.attach_allowed.insert(path.clone());
                if self.attach_file(&path) {
                    return true;
                }
            } else {
                self.pane.apply(PaneEvent::Info(format!(
                    "image not attached: {}",
                    govrun_tui::sanitize(&path.display().to_string())
                )));
            }
        }
        self.attach_continue();
        true
    }

    /// Starts reading `path` into a chip off the UI thread; true when a
    /// job started (the flow waits for it), false when it was refused at
    /// once (said).
    fn attach_file(&mut self, path: &Path) -> bool {
        if let Some(why) = self.attach_refusal() {
            self.pane
                .apply(PaneEvent::Info(format!("image not attached: {why}")));
            return false;
        }
        if !self.chip_room() {
            self.over_turn_notice(&shown(path, &self.workspace));
            return false;
        }
        let (_, _, api) = self.model_images.get();
        let (path, ws) = (path.to_path_buf(), self.workspace.clone());
        if let Some(f) = self.attach_flow.as_mut() {
            f.working = true;
        }
        self.spawn_attach_job(
            move || JobDone::File(chip(&path, &ws, &api, Caps::default())),
            false,
        );
        true
    }

    /// A bare path the user confirmed: outside the start folder it asks
    /// first, like an `@image` path.
    pub(crate) fn attach_confirmed(&mut self, path: &Path) {
        self.attach_flow = Some(AttachFlow {
            text: None,
            paths: std::iter::once(path.to_path_buf()).collect(),
            asking: None,
            working: false,
        });
        self.attach_continue();
    }

    fn add_chip(&mut self, c: Chip) {
        if self.pane.chips.len() >= self.image_cfg.per_turn as usize {
            self.over_turn_notice(&c.shown);
            return;
        }
        self.pane.chips.push(c);
        self.pane.redraw();
    }

    /// Ctrl+V: the clipboard read and the image prepared off the UI
    /// thread; then, once the chip is accepted, saved under
    /// `.govrun/images/<session>/` (private, never through a link). Any
    /// failure is a notice; nothing waits on it.
    pub(crate) fn paste_image(&mut self) {
        if let Some(why) = self.attach_refusal() {
            self.pane
                .apply(PaneEvent::Notice(format!("image not attached: {why}")));
            return;
        }
        if !self.chip_room() {
            self.over_turn_notice("the clipboard image");
            return;
        }
        let os = std::env::consts::OS;
        let (_, _, api) = self.model_images.get();
        let n = self.clip_count + 1;
        let shown_as = shown(
            &clip_path(&self.workspace, &self.task_id.to_string(), n),
            &self.workspace,
        );
        let io = self.clipboard.take();
        self.spawn_attach_job(
            move || {
                let mut io = io;
                let read = match io.as_mut() {
                    Some(io) => io.read_image(os),
                    None => crate::copy::SystemClipboard.read_image(os),
                };
                let r = read.and_then(|bytes| {
                    let name = format!("{n}.png");
                    chip_from_bytes(&name, shown_as, &bytes, &api, Caps::default())
                        .map(|c| (bytes, c))
                });
                JobDone::Clip(io, r)
            },
            true,
        );
    }

    /// The clipboard job's answer: the chip, if there is room, saved first.
    fn clip_done(&mut self, r: Result<(Vec<u8>, Chip), String>) {
        let (bytes, c) = match r {
            Ok(x) => x,
            Err(e) => {
                self.pane.apply(PaneEvent::Notice(not_pasted(&e)));
                return;
            }
        };
        if self.pane.chips.len() >= self.image_cfg.per_turn as usize {
            self.over_turn_notice(&c.shown);
            return;
        }
        self.clip_count += 1;
        match save_private(
            &self.workspace,
            &self.task_id.to_string(),
            self.clip_count,
            &bytes,
        ) {
            Ok(_) => self.add_chip(c),
            Err(e) => self
                .pane
                .apply(PaneEvent::Notice(not_pasted(&e.to_string()))),
        }
    }

    /// The chips as the agent takes them, cleared from the input.
    pub(crate) fn take_chips(&mut self) -> Vec<govrun_agent::images::StagedImage> {
        if !self.pane.chips.is_empty() {
            self.pane.redraw();
        }
        std::mem::take(&mut self.pane.chips)
            .into_iter()
            .map(|c| govrun_agent::images::StagedImage {
                path: c.shown,
                prepared: c.prepared,
            })
            .collect()
    }
}

/// Creates folder `p` owner-only (0700 on unix) when it is missing; an
/// existing one must be a real folder, never a link.
fn private_dir(p: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => Err(std::io::Error::other(format!(
            "{} is a link or not a folder",
            p.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().mode(0o700).create(p)?;
            }
            #[cfg(not(unix))]
            std::fs::DirBuilder::new().create(p)?;
            let m = std::fs::symlink_metadata(p)?;
            if m.file_type().is_symlink() || !m.is_dir() {
                return Err(std::io::Error::other(format!(
                    "{} is a link or not a folder",
                    p.display()
                )));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// A new file opened for writing owner-only (0600), never through a link
/// and never over an existing file (`O_EXCL`, `O_NOFOLLOW`).
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)
}

/// Saves the `n`th clipboard image of `session` under
/// `.govrun/images/<session>/<n>.png`: every folder a real folder (none a
/// link), new ones 0700, the file new and 0600, and `images/.gitignore`
/// keeping the folder out of git.
pub fn save_private(
    workspace: &Path,
    session: &str,
    n: u32,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let govrun = workspace.join(".govrun");
    let images = govrun.join("images");
    let dir = images.join(session);
    for d in [&govrun, &images, &dir] {
        private_dir(d)?;
    }
    if let Ok(mut f) = create_private(&images.join(".gitignore")) {
        let _ = f.write_all(b"*\n");
    }
    let path = clip_path(workspace, session, n);
    let mut f = create_private(&path)?;
    f.write_all(bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_image_words_are_taken_out_of_the_message() {
        let (t, p) = take_at_images("why is @image bug.png red and @image \"my shot.png\" blue");
        assert_eq!(t, "why is red and blue");
        assert_eq!(p, vec!["bug.png", "my shot.png"]);
        let (t, p) = take_at_images("mail me@image.com");
        assert_eq!(t, "mail me@image.com");
        assert!(p.is_empty());
        let (t, p) = take_at_images("@image");
        assert_eq!((t.as_str(), p.len()), ("@image", 0));
    }

    #[test]
    fn clipboard_outputs_decode() {
        let png = b"\x89PNG".to_vec();
        assert_eq!(
            decode_clip("«data PNGf89504E47»\n".as_bytes(), ClipOut::AppleHex),
            Some(png.clone())
        );
        assert_eq!(
            decode_clip(b"iVBORw==\r\n", ClipOut::Base64),
            Some(png.clone())
        );
        assert_eq!(decode_clip(b"", ClipOut::Raw), None);
        // A non-hex or multi-byte character is refused, never sliced.
        assert_eq!(
            decode_clip("«data PNGfé9»".as_bytes(), ClipOut::AppleHex),
            None
        );
        assert_eq!(
            decode_clip("«data PNGfzz»".as_bytes(), ClipOut::AppleHex),
            None
        );
        assert_eq!(decode_clip(b"", ClipOut::Base64), None);
    }
}
