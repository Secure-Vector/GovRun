//! `/voice`: speech to text in the input, run on this machine by
//! OpenAI's Whisper base.en ([`govrun_voice`]). Hold Space to talk (or
//! tap it, `/voice tap`); the words land at the end of the input and wait
//! for Enter. Only the user starts it: no tool, no model and no setting
//! from a repository can install the model or open the microphone. The
//! audio stays in memory and is dropped after each transcription.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_voice::engine::{MicCheck, MicError, Recorder, Transcriber};
use govrun_voice::live::{Job, Kind, Live};
use govrun_voice::{model, text};

use crate::PaneEvent;
use crate::pane::PaneAction;

/// The footer while a hold may be starting.
pub const KEEP_HOLDING: &str = "keep holding…";
/// The footer while recording in hold mode.
pub const LISTENING: &str = "listening… · let go of space to stop · Esc cancels";
/// The footer while recording in tap mode.
pub const REC_TAP: &str = "● rec · space to send · Esc cancels";
/// The footer while the microphone opens.
pub const OPENING: &str = "opening microphone…";
/// The footer while the words are worked out.
pub const TRANSCRIBING: &str = "transcribing…";
/// Nothing was said.
pub const NO_SPEECH: &str = "no speech heard";
/// Esc or Ctrl-C while recording or transcribing.
pub const CANCELLED: &str = "voice cancelled · input as it was";
/// `n` (or any other key) to the download ask.
pub const DECLINED: &str = "voice stays off · nothing downloaded";
/// The dim footer word when voice is on and the input is empty.
pub const HOLD_TO_TALK: &str = "hold space to talk";
/// The same in tap mode.
pub const TAP_TO_TALK: &str = "tap space to talk";

/// In tap mode a Space this soon after the start is the same tap
/// repeating, not the stop.
pub const TAP_DEBOUNCE: Duration = Duration::from_millis(400);
/// How long the microphone is opened to check it when voice is turned on.
pub const MIC_CHECK: Duration = Duration::from_millis(400);

/// Where voice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

/// The pane's side of voice: what the keys do. No audio here.
#[derive(Debug, Clone, Default)]
pub struct VoiceUi {
    /// `/voice` on.
    pub on: bool,
    /// Tap mode; else hold.
    pub tap: bool,
    pub hold: govrun_voice::hold::HoldDetector,
    pub phase: Phase,
    /// The input as it was when recording started: a cancel puts it back.
    pub saved: Option<String>,
    /// When recording started.
    pub started: Option<Instant>,
    /// The words so far while talking, shown dimmed after the input.
    pub partial: Option<String>,
    /// The download ask waits for `y`, `n` or Esc.
    pub offer: bool,
    /// Spaces a hold typed and took back: a failed start returns them.
    pub spaces: usize,
    /// The model download runs: Esc cancels it.
    pub downloading: bool,
}

impl VoiceUi {
    /// Recording or transcribing.
    pub fn busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    /// The footer's dim word for an empty input.
    pub fn talk_hint(&self) -> &'static str {
        if self.tap { TAP_TO_TALK } else { HOLD_TO_TALK }
    }
}

/// `[voice] enabled` and `mode` in the user config text, edited in place
/// (comments, order, every other key kept).
pub fn set_voice_keys(text: &str, on: bool, tap: bool) -> Result<String, String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| {
        e.to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    if !doc.contains_key("voice") {
        doc.insert("voice", toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let Some(t) = doc["voice"].as_table_like_mut() else {
        return Err("`voice` is not a table".to_string());
    };
    t.insert("enabled", toml_edit::value(on));
    t.insert("mode", toml_edit::value(if tap { "tap" } else { "hold" }));
    Ok(doc.to_string())
}

/// Saves [`set_voice_keys`] into the user config at `path`: a missing
/// file is created, an unreadable or unparsable one never overwritten.
pub fn save(path: &Path, on: bool, tap: bool) -> Result<(), String> {
    let text = crate::setup::read_optional(path)?.unwrap_or_default();
    let out = set_voice_keys(&text, on, tap).map_err(|e| {
        format!(
            "{}: {e} (fix it or remove it; nothing was written)",
            path.display()
        )
    })?;
    crate::setup::write_atomic(path, &out).map_err(|e| format!("{}: {e}", path.display()))
}

/// The state line `/voice` prints.
pub fn state_line(on: bool, tap: bool) -> String {
    match (on, tap) {
        (false, _) => "voice: off".to_string(),
        (true, false) => "voice: on (hold space)".to_string(),
        (true, true) => "voice: tap (tap space to start, tap again to send)".to_string(),
    }
}

/// Whether what was said goes as a task now: tap mode or `auto_submit`,
/// three words or more, and never a line the input would run as a
/// command (`/…` or `!…`): that one waits in the input for Enter.
pub fn should_send(said: &str, tap: bool, auto_submit: bool) -> bool {
    (tap || auto_submit)
        && text::words(said) >= text::SUBMIT_WORDS
        && !said.trim_start().starts_with(['/', '!'])
}

/// What a background job sends back.
enum Done {
    Progress(u64, u64),
    Installed(Result<PathBuf, String>),
    /// The microphone check when voice is turned on.
    Checked {
        tap: bool,
        result: Result<MicCheck, MicError>,
    },
    /// The microphone opened (or not) for recording `round`.
    Opened {
        round: u64,
        rec: Result<Recorder, String>,
    },
    /// A decode for recording `round`: its words, `None` for none.
    Decoded {
        round: u64,
        job: Job,
        words: Result<Option<String>, String>,
    },
    /// The installed model failed its check before loading: removed.
    Broken(String),
    /// The warm-up ended: `Some` says why the engine did not load.
    Warm(Option<String>),
}

/// The harness's side: the microphone, the model and the jobs. Opening
/// the microphone, checking it and transcribing run off the UI thread.
pub struct VoiceRt {
    recorder: Option<Recorder>,
    /// The microphone is being opened for the current recording.
    opening: bool,
    /// The hold ended while it was opening: stop as soon as it opens.
    stop_when_open: bool,
    /// The check made when voice is turned on is running.
    checking: bool,
    /// The words while talking: what to decode next ([`Live`]).
    live: Live,
    /// The whole take once stopped, for the final decode.
    final_audio: Option<Vec<f32>>,
    /// Loaded (after one full check) once, kept for the session.
    engine: Arc<Mutex<Option<Arc<Transcriber>>>>,
    /// The engine is loaded: read without taking its lock (a load holds
    /// it for a second or more, and the UI never waits on it).
    ready: Arc<AtomicBool>,
    /// The warm-up runs.
    warming: bool,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    /// Bumped by every start and cancel: a late result for an older
    /// recording is dropped.
    round: u64,
    /// The running download; Esc aborts it.
    download: Option<tokio::task::JoinHandle<()>>,
    /// `[voice] auto_submit`.
    pub auto_submit: bool,
}

impl Default for VoiceRt {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        VoiceRt {
            recorder: None,
            opening: false,
            stop_when_open: false,
            checking: false,
            live: Live::default(),
            final_audio: None,
            engine: Arc::new(Mutex::new(None)),
            ready: Arc::new(AtomicBool::new(false)),
            warming: false,
            tx,
            rx,
            round: 0,
            download: None,
            auto_submit: false,
        }
    }
}

/// The models folder, or the line saying there is none.
fn dir() -> Result<PathBuf, String> {
    model::models_dir().ok_or_else(|| "no data folder for the voice model".to_string())
}

impl crate::Harness {
    /// `/voice` (`None` toggles), `/voice hold`, `/voice tap`, `/voice off`.
    pub(crate) fn voice_slash(&mut self, arg: crate::slash::VoiceArg) {
        use crate::slash::VoiceArg;
        let (on, tap) = match arg {
            VoiceArg::Toggle => (!self.pane.voice.on, self.pane.voice.tap),
            VoiceArg::Hold => (true, false),
            VoiceArg::Tap => (true, true),
            VoiceArg::Off => (false, self.pane.voice.tap),
        };
        if !on {
            self.voice_cancel_now();
            self.pane.voice.on = false;
            self.voice_save(false, tap);
            return;
        }
        if !govrun_voice::AVAILABLE {
            self.pane
                .apply(PaneEvent::Info(govrun_voice::NOT_IN_BUILD.to_string()));
            return;
        }
        self.pane.voice.tap = tap;
        let dir = match dir() {
            Ok(d) => d,
            Err(e) => {
                self.pane.apply(PaneEvent::Info(e));
                return;
            }
        };
        if !model::installed(&dir) {
            if self.voice.download.is_some() {
                self.pane.hint = Some("the voice model is downloading · Esc cancels".to_string());
                return;
            }
            // The ask only when nothing else is waiting for a key.
            if self.pane.voice_modal_open() {
                self.pane.hint = Some("answer what is open first, then /voice".to_string());
                return;
            }
            // Nothing is fetched without a yes.
            let mut lines = vec![model::INTRO.to_string()];
            lines.extend(model::facts().into_iter().map(|f| format!("· {f}")));
            self.pane.apply(PaneEvent::Info(lines.join("\n")));
            self.pane.voice.offer = true;
            self.pane.hint = Some(model::ask_line(&dir));
            return;
        }
        self.voice_turn_on(tap);
    }

    /// Opens the microphone once as a check (off the UI thread); the
    /// answer turns voice on and saves it, or keeps it off.
    fn voice_turn_on(&mut self, tap: bool) {
        if self.voice.checking {
            return;
        }
        self.voice.checking = true;
        self.pane.hint = Some(OPENING.to_string());
        let tx = self.voice.tx.clone();
        self.runtime.spawn_blocking(move || {
            let result = govrun_voice::engine::check_mic(MIC_CHECK);
            let _ = tx.send(Done::Checked { tap, result });
        });
    }

    fn voice_checked(&mut self, tap: bool, result: Result<MicCheck, MicError>) {
        self.voice.checking = false;
        if self.pane.hint.as_deref() == Some(OPENING) {
            self.pane.hint = None;
        }
        match result {
            Err(e) => {
                self.pane.voice.on = false;
                self.pane
                    .apply(PaneEvent::Info(format!("voice stays off: {e}")));
            }
            Ok(heard) => {
                self.pane.voice.on = true;
                self.pane.voice.tap = tap;
                self.voice_save(true, tap);
                self.voice_warm();
                if heard == MicCheck::Silent {
                    self.pane.apply(PaneEvent::Info(
                        "no sound from the microphone yet: if macOS asked, allow it; else check System Settings > Privacy & Security > Microphone".to_string(),
                    ));
                }
            }
        }
    }

    fn voice_save(&mut self, on: bool, tap: bool) {
        let state = state_line(on, tap);
        let saved = match self.user_config.clone() {
            Some(path) => save(&path, on, tap),
            None => Err("no config folder".to_string()),
        };
        let line = match saved {
            Ok(()) => format!("{state} · saved to your config"),
            Err(e) => format!(
                "{state} · for this session, not saved: {}",
                crate::pane::shown(&e)
            ),
        };
        self.pane.apply(PaneEvent::Info(line));
    }

    /// One voice action from the pane.
    pub(crate) fn voice_act(&mut self, a: PaneAction) {
        match a {
            PaneAction::VoiceStart => self.voice_start(),
            PaneAction::VoiceStop => self.voice_stop(),
            PaneAction::VoiceCancel => self.voice_cancel_now(),
            PaneAction::VoiceInstall => self.voice_install(),
            _ => {}
        }
    }

    /// Opens the microphone off the UI thread; [`Done::Opened`] starts
    /// the recording.
    fn voice_start(&mut self) {
        self.voice.round += 1;
        self.voice.recorder = None;
        self.voice.live = Live::default();
        self.voice.final_audio = None;
        let ready = dir().and_then(|d| {
            if model::installed(&d) {
                Ok(())
            } else {
                Err("the voice model is not installed: /voice installs it".to_string())
            }
        });
        if let Err(e) = ready {
            self.pane.voice_start_failed(Some(e));
            return;
        }
        self.voice.opening = true;
        self.voice.stop_when_open = false;
        self.pane.hint = Some(OPENING.to_string());
        let round = self.voice.round;
        let tx = self.voice.tx.clone();
        self.runtime.spawn_blocking(move || {
            let rec = Recorder::start().map_err(|e| e.to_string());
            let _ = tx.send(Done::Opened { round, rec });
        });
    }

    fn voice_opened(&mut self, rec: Result<Recorder, String>) {
        self.voice.opening = false;
        match rec {
            Ok(r) => {
                self.voice.recorder = Some(r);
                self.voice.live.start(Instant::now());
                if std::mem::take(&mut self.voice.stop_when_open) {
                    self.voice_stop();
                } else {
                    let hint = if self.pane.voice.tap {
                        REC_TAP
                    } else {
                        LISTENING
                    };
                    self.pane.hint = Some(hint.to_string());
                }
            }
            Err(e) => self.pane.voice_start_failed(Some(e)),
        }
    }

    fn voice_stop(&mut self) {
        let Some(rec) = self.voice.recorder.take() else {
            if self.voice.opening {
                // Let go before the microphone opened: stopped once it does.
                self.voice.stop_when_open = true;
            } else {
                self.pane.voice_abort(None);
            }
            return;
        };
        let audio = rec.finish();
        let live = &self.voice.live;
        if audio.len() < (govrun_voice::engine::RATE as usize) / 5
            && live.committed().is_empty()
            && !live.busy()
        {
            // Under a fifth of a second: nothing to work out.
            self.pane.voice_abort(Some(NO_SPEECH.to_string()));
            return;
        }
        self.pane.voice.phase = Phase::Transcribing;
        self.pane.hint = Some(TRANSCRIBING.to_string());
        let total = audio.len();
        self.voice.final_audio = Some(audio);
        // The final starts at once; a partial still decoding is stale and
        // its words are dropped when they land.
        let job = self.voice.live.stop(total);
        self.voice_final(job);
    }

    /// The final decode over what was not committed.
    fn voice_final(&mut self, job: Job) {
        let audio = self
            .voice
            .final_audio
            .as_deref()
            .map_or_else(Vec::new, |a| {
                a[job.start.min(a.len())..job.end.min(a.len())].to_vec()
            });
        self.voice_decode(job, audio);
    }

    /// One decode off the UI thread; the first one checks the whole model
    /// file against its pin before loading it.
    fn voice_decode(&mut self, job: Job, audio: Vec<f32>) {
        let round = self.voice.round;
        let tx = self.voice.tx.clone();
        let engine = self.voice.engine.clone();
        let ready = self.voice.ready.clone();
        let partial = job.kind == Kind::Partial;
        self.runtime.spawn_blocking(move || {
            let words = if audio.len() < (govrun_voice::engine::RATE as usize) / 5 {
                Ok(None)
            } else {
                match engine_get(&engine, &ready) {
                    Err(Fail::Broken(e)) => {
                        let _ = tx.send(Done::Broken(e));
                        return;
                    }
                    Err(Fail::Other(e)) => Err(e),
                    Ok(t) => t
                        .transcribe_as(&audio, partial)
                        .map(|raw| text::clean(&raw)),
                }
            };
            drop(audio);
            let _ = tx.send(Done::Decoded { round, job, words });
        });
    }

    /// Checks, loads and runs the engine once in the background, so the
    /// first words while talking come quickly: at session start with
    /// voice on, when voice is turned on, and when a hold begins with the
    /// engine still cold. Never on the UI thread; once per session.
    pub(crate) fn voice_warm(&mut self) {
        if !govrun_voice::AVAILABLE
            || self.voice.warming
            || self.voice.ready.load(Ordering::Acquire)
            || !dir().is_ok_and(|d| model::installed(&d))
        {
            return;
        }
        self.voice.warming = true;
        let tx = self.voice.tx.clone();
        let engine = self.voice.engine.clone();
        let ready = self.voice.ready.clone();
        self.runtime.spawn_blocking(move || {
            let r = match engine_get(&engine, &ready) {
                Ok(_) => None,
                Err(Fail::Broken(e)) => {
                    let _ = tx.send(Done::Broken(e));
                    None
                }
                Err(Fail::Other(e)) => Some(e),
            };
            let _ = tx.send(Done::Warm(r));
        });
    }

    /// While recording: the next partial or commit when one is due.
    fn voice_live(&mut self) {
        if self.pane.voice.phase != Phase::Recording {
            return;
        }
        let now = Instant::now();
        let Some(rec) = &self.voice.recorder else {
            return;
        };
        // Partials start once the engine is warm; until then, warm it.
        if !self.voice.ready.load(Ordering::Acquire) {
            self.voice_warm();
            return;
        }
        if !self.voice.live.due(now) {
            return;
        }
        let rest = rec.audio_from(self.voice.live.committed_at());
        if let Some(job) = self.voice.live.plan(now, &rest) {
            let n = (job.end - job.start).min(rest.len());
            let mut rest = rest;
            rest.truncate(n);
            self.voice_decode(job, rest);
        }
    }

    /// A decode's words: a partial shown dimmed, a commit into the input,
    /// the final one ending the take.
    fn voice_decoded(&mut self, job: Job, words: Result<Option<String>, String>) {
        let words = match words {
            Ok(w) => w,
            // A failed final ends the take; a failed partial or commit is
            // skipped.
            Err(e) if job.kind == Kind::Final => {
                self.voice_reset_take();
                self.pane.voice_abort(Some(e));
                return;
            }
            Err(_) => None,
        };
        if job.kind == Kind::Commit
            && let Some(w) = &words
        {
            self.pane.voice_commit(w);
        }
        let last = words.clone();
        self.voice.live.finished(job, words);
        self.pane.voice.partial = self.voice.live.partial().map(str::to_string);
        if job.kind != Kind::Final || !self.voice.live.done() {
            return;
        }
        let total = self.voice.live.committed().to_string();
        self.voice_reset_take();
        if total.is_empty() {
            self.pane.voice_abort(Some(NO_SPEECH.to_string()));
            return;
        }
        let send = should_send(&total, self.pane.voice.tap, self.voice.auto_submit);
        self.pane.voice_insert(last.as_deref().unwrap_or(""));
        if send {
            let enter = crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            );
            let a = self.pane.on_key(enter);
            // Never a command (see [`should_send`]): a task.
            let _ = self.act(a);
        }
    }

    fn voice_reset_take(&mut self) {
        self.voice.live = Live::default();
        self.voice.final_audio = None;
    }

    /// Stops the microphone, drops a pending result and aborts a running
    /// download (its partial file goes with it); the pane puts the input
    /// back.
    fn voice_cancel_now(&mut self) {
        self.voice.round += 1;
        self.voice.recorder = None;
        self.voice_reset_take();
        self.voice.opening = false;
        self.voice.stop_when_open = false;
        if let Some(job) = self.voice.download.take() {
            job.abort();
            self.pane.voice.downloading = false;
            self.pane.hint = Some("download cancelled".to_string());
        }
        if self.pane.voice.busy() {
            self.pane.voice_cancel();
        }
    }

    fn voice_install(&mut self) {
        if self.voice.download.is_some() {
            return;
        }
        let dir = match dir() {
            Ok(d) => d,
            Err(e) => {
                self.pane.apply(PaneEvent::Info(e));
                return;
            }
        };
        let registry = match model::registry(std::env::var(model::REGISTRY_ENV).ok().as_deref()) {
            Ok(r) => r,
            Err(e) => {
                self.pane.apply(PaneEvent::Info(e));
                return;
            }
        };
        self.pane.voice.downloading = true;
        self.pane.hint = Some(format!("downloading {} … · Esc cancels", model::MODEL_NAME));
        let tx = self.voice.tx.clone();
        let job = self.runtime.spawn(async move {
            let mut shown = u64::MAX;
            let p = tx.clone();
            let r = model::download(&dir, &registry, move |done, total| {
                let mb = done / 1_000_000;
                if mb != shown {
                    shown = mb;
                    let _ = p.send(Done::Progress(done, total));
                }
            })
            .await;
            let _ = tx.send(Done::Installed(r));
        });
        self.voice.download = Some(job);
    }

    /// Time passing: a hold let go, a recording at its limit, a job done.
    /// True when the screen changed.
    pub(crate) fn voice_tick(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        let hint = self.pane.hint.clone();
        let a = self.pane.voice_tick(now);
        if a != PaneAction::None {
            self.voice_act(a);
            changed = true;
        }
        if self.pane.voice.hold.warming() {
            self.voice_warm();
        }
        self.voice_live();
        if let Some(rec) = &self.voice.recorder {
            let quiet =
                self.pane.voice.tap && rec.silent_for() >= govrun_voice::engine::SILENCE_STOP;
            if rec.full() || quiet {
                self.voice_stop();
                changed = true;
            }
        }
        while let Ok(d) = self.voice.rx.try_recv() {
            changed = true;
            match d {
                Done::Progress(done, total) if self.voice.download.is_some() => {
                    self.pane.hint = Some(format!(
                        "downloading {} · {} / {} · Esc cancels",
                        model::MODEL_NAME,
                        model::mb(done).trim_end_matches(" MB"),
                        model::mb(total)
                    ));
                }
                Done::Progress(..) => {}
                Done::Installed(r) => {
                    self.voice.download = None;
                    self.pane.voice.downloading = false;
                    self.pane.hint = None;
                    match r {
                        Ok(p) => {
                            self.pane.apply(PaneEvent::Info(format!(
                                "{} saved to {} · govrun voice remove deletes it",
                                model::MODEL_NAME,
                                p.display()
                            )));
                            let tap = self.pane.voice.tap;
                            self.voice_turn_on(tap);
                        }
                        Err(e) => self.pane.apply(PaneEvent::Info(format!(
                            "voice model download failed: {e} · voice stays off"
                        ))),
                    }
                }
                Done::Checked { tap, result } => self.voice_checked(tap, result),
                Done::Opened { round, rec } if round == self.voice.round => {
                    self.voice_opened(rec);
                }
                // A cancelled start: the microphone closes as it drops.
                Done::Opened { .. } => {}
                Done::Decoded { round, job, words } if round == self.voice.round => {
                    self.voice_decoded(job, words);
                }
                Done::Decoded { .. } => {}
                Done::Warm(why) => {
                    self.voice.warming = false;
                    if let Some(e) = why {
                        self.pane.apply(PaneEvent::Info(format!(
                            "voice engine did not load: {}",
                            crate::pane::shown(&e)
                        )));
                    }
                }
                Done::Broken(e) => {
                    self.voice.round += 1;
                    self.voice.recorder = None;
                    self.voice_reset_take();
                    self.pane.voice_abort(None);
                    self.pane.voice.on = false;
                    self.pane.apply(PaneEvent::Info(format!(
                        "the voice model failed its check and was removed ({}) · /voice downloads it again",
                        crate::pane::shown(&e)
                    )));
                }
            }
        }
        changed || self.pane.hint != hint
    }
}

/// Why the engine is not there.
enum Fail {
    /// The model failed its full check: removed.
    Broken(String),
    Other(String),
}

/// The engine, loaded on first use: the model checked against its pin,
/// loaded, and run once on silence (the GPU's first run is the slow
/// one). The lock makes that happen once, whoever asks first.
fn engine_get(
    engine: &Mutex<Option<Arc<Transcriber>>>,
    ready: &AtomicBool,
) -> Result<Arc<Transcriber>, Fail> {
    let mut slot = engine
        .lock()
        .map_err(|_| Fail::Other("voice engine lock".to_string()))?;
    if let Some(t) = slot.as_ref() {
        return Ok(t.clone());
    }
    let d = dir().map_err(Fail::Other)?;
    if let Err(e) = model::verify(&d) {
        let _ = model::remove(&d);
        return Err(Fail::Broken(e));
    }
    let t = Arc::new(Transcriber::load(&model::model_path(&d)).map_err(Fail::Other)?);
    let _ = t.transcribe_as(&[0.0; govrun_voice::engine::RATE as usize], true);
    *slot = Some(t.clone());
    ready.store(true, Ordering::Release);
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spoken_command_is_never_sent_on_its_own() {
        assert!(should_send("run the tests now", true, false));
        assert!(should_send("run the tests now", false, true));
        assert!(!should_send("run the tests now", false, false));
        assert!(!should_send("two words", true, true));
        assert!(!should_send("/quit the session now", true, true));
        assert!(!should_send(" !rm -rf everything here", true, true));
    }

    #[test]
    fn the_voice_keys_are_saved_in_place() {
        let text = "# mine\n[ui]\nmouse = false\n";
        let out = set_voice_keys(text, true, false).unwrap();
        assert!(out.starts_with("# mine\n[ui]\nmouse = false\n"), "{out}");
        let v = govrun_core::config::voice_from(&out);
        assert!(v.enabled && !v.tap());
        let out = set_voice_keys(&out, false, true).unwrap();
        let v = govrun_core::config::voice_from(&out);
        assert!(!v.enabled && v.tap());
        assert!(set_voice_keys("voice = 3\n", true, true).is_err());
        assert!(set_voice_keys("[[x", true, true).is_err());
    }

    #[test]
    fn a_saved_file_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("config.toml");
        save(&p, true, true).unwrap();
        let v = govrun_core::config::voice_from(&std::fs::read_to_string(&p).unwrap());
        assert!(v.enabled && v.tap());
        // The whole config still loads with the section in it.
        assert!(
            govrun_core::config::Config::from_toml_str(&std::fs::read_to_string(&p).unwrap())
                .is_ok()
        );
        std::fs::write(&p, "[[broken").unwrap();
        assert!(save(&p, false, false).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[[broken");
    }
}
