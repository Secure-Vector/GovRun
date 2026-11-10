//! The microphone and the transcription. Audio is kept in memory, mono
//! at 16 kHz, at most [`MAX_RECORDING`]; it is dropped once transcribed
//! and never written to disk or logged (only its length is).

use std::time::Duration;

/// The longest recording kept; capture stops there.
pub const MAX_RECORDING: Duration = Duration::from_secs(120);
/// Tap mode stops after this long without speech.
pub const SILENCE_STOP: Duration = Duration::from_secs(15);
/// The sample rate Whisper takes.
pub const RATE: u32 = 16_000;
/// A chunk louder than this (RMS, full scale 1.0) counts as speech.
pub const SPEECH_RMS: f32 = 0.01;

/// Why the microphone did not open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicError {
    NoDevice,
    Denied,
    /// Voice is not in this build.
    Unavailable,
    Other(String),
}

impl std::fmt::Display for MicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MicError::NoDevice => f.write_str("no microphone found: connect one or pick an input in the system's sound settings"),
            MicError::Denied => f.write_str(
                "the microphone is not allowed for this terminal: allow it in System Settings > Privacy & Security > Microphone, then restart the terminal",
            ),
            MicError::Unavailable => f.write_str(crate::NOT_IN_BUILD),
            MicError::Other(e) => write!(f, "the microphone did not open: {e}"),
        }
    }
}

/// What the microphone check heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicCheck {
    /// Sound came in.
    Heard,
    /// Only silence: permission may still be pending or denied.
    Silent,
}

/// `samples` at `from` Hz, at `to` Hz (linear interpolation).
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 {
        return samples.to_vec();
    }
    let ratio = f64::from(from) / f64::from(to);
    let n = ((samples.len() as f64) / ratio).floor() as usize;
    (0..n)
        .map(|i| {
            let x = i as f64 * ratio;
            let j = x.floor() as usize;
            let t = (x - j as f64) as f32;
            let a = samples[j.min(samples.len() - 1)];
            let b = samples[(j + 1).min(samples.len() - 1)];
            a + (b - a) * t
        })
        .collect()
}

/// The RMS of `samples`.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Interleaved `frames` of `channels` as one mono channel.
pub fn mono(frames: &[f32], channels: usize) -> impl Iterator<Item = f32> + '_ {
    let c = channels.max(1);
    frames
        .chunks(c)
        .map(move |f| f.iter().sum::<f32>() / f.len() as f32)
}

#[cfg(target_os = "macos")]
pub use imp::{Recorder, Transcriber, check_mic};

#[cfg(not(target_os = "macos"))]
pub use stub::{Recorder, Transcriber, check_mic};

#[cfg(target_os = "macos")]
mod imp {
    use std::path::Path;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use super::{MAX_RECORDING, MicCheck, MicError, RATE, SPEECH_RMS, mono, resample, rms};

    struct Shared {
        samples: Vec<f32>,
        rate: u32,
        cap: usize,
        loud_at: Instant,
    }

    /// A recording from the default input. The stream lives on its own
    /// thread (an audio stream is not `Send` everywhere); dropping the
    /// recorder stops it and drops the audio.
    pub struct Recorder {
        stop: Option<mpsc::Sender<()>>,
        thread: Option<JoinHandle<()>>,
        shared: Arc<Mutex<Shared>>,
        started: Instant,
    }

    fn mic_error(e: &cpal::Error) -> MicError {
        match e.kind() {
            cpal::ErrorKind::PermissionDenied => MicError::Denied,
            cpal::ErrorKind::DeviceNotAvailable => MicError::NoDevice,
            _ => MicError::Other(e.to_string()),
        }
    }

    impl Recorder {
        /// Opens the default input and starts recording.
        pub fn start() -> Result<Recorder, MicError> {
            let now = Instant::now();
            let shared = Arc::new(Mutex::new(Shared {
                samples: Vec::new(),
                rate: RATE,
                cap: 0,
                loud_at: now,
            }));
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), MicError>>();
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let sh = shared.clone();
            let thread = std::thread::Builder::new()
                .name("govrun-voice-mic".into())
                .spawn(move || {
                    let stream = match open(sh) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    // Until stopped (or the recorder is dropped).
                    let _ = stop_rx.recv();
                    drop(stream);
                })
                .map_err(|e| MicError::Other(e.to_string()))?;
            let rec = Recorder {
                stop: Some(stop_tx),
                thread: Some(thread),
                shared,
                started: now,
            };
            match ready_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(())) => Ok(rec),
                Ok(Err(e)) => Err(e),
                Err(_) => {
                    // Stuck opening: the thread is let go, never waited on.
                    let mut rec = rec;
                    rec.thread.take();
                    rec.stop.take();
                    Err(MicError::Other("the microphone did not start".into()))
                }
            }
        }

        /// How long it has recorded.
        pub fn elapsed(&self) -> Duration {
            self.started.elapsed()
        }

        /// How long since the last chunk loud enough to be speech.
        pub fn silent_for(&self) -> Duration {
            self.shared
                .lock()
                .map(|s| s.loud_at.elapsed())
                .unwrap_or_default()
        }

        /// The recording reached [`MAX_RECORDING`].
        pub fn full(&self) -> bool {
            self.elapsed() >= MAX_RECORDING
                || self
                    .shared
                    .lock()
                    .is_ok_and(|s| s.cap > 0 && s.samples.len() >= s.cap)
        }

        /// The audio so far from `at` (in samples at [`RATE`]), mono at
        /// [`RATE`]; the recording goes on.
        pub fn audio_from(&self, at: usize) -> Vec<f32> {
            let (part, rate) = match self.shared.lock() {
                Ok(s) => {
                    let src = (at as u64 * u64::from(s.rate) / u64::from(RATE)) as usize;
                    (s.samples[src.min(s.samples.len())..].to_vec(), s.rate)
                }
                Err(_) => return Vec::new(),
            };
            resample(&part, rate, RATE)
        }

        /// Stops and hands back the audio, mono at [`RATE`].
        pub fn finish(mut self) -> Vec<f32> {
            self.halt();
            let (samples, rate) = match self.shared.lock() {
                Ok(mut s) => (std::mem::take(&mut s.samples), s.rate),
                Err(_) => (Vec::new(), RATE),
            };
            resample(&samples, rate, RATE)
        }

        fn halt(&mut self) {
            if let Some(tx) = self.stop.take() {
                let _ = tx.send(());
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            self.halt();
            if let Ok(mut s) = self.shared.lock() {
                s.samples = Vec::new();
            }
        }
    }

    fn open(shared: Arc<Mutex<Shared>>) -> Result<cpal::Stream, MicError> {
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or(MicError::NoDevice)?;
        let supported = device.default_input_config().map_err(|e| mic_error(&e))?;
        let config = supported.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate;
        if let Ok(mut s) = shared.lock() {
            s.rate = rate;
            s.cap = (rate as usize) * (MAX_RECORDING.as_secs() as usize);
        }
        let push = move |frames: &[f32]| {
            let loud = rms(frames) > SPEECH_RMS;
            if let Ok(mut s) = shared.lock() {
                if loud {
                    s.loud_at = Instant::now();
                }
                let room = s.cap.saturating_sub(s.samples.len());
                s.samples.extend(mono(frames, channels).take(room));
            }
        };
        let err = |_e: cpal::Error| {};
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
                config,
                move |d: &[f32], _: &_| push(d),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
                config,
                move |d: &[i16], _: &_| {
                    let f: Vec<f32> = d.iter().map(|&s| f32::from(s) / 32_768.0).collect();
                    push(&f);
                },
                err,
                None,
            ),
            cpal::SampleFormat::I32 => device.build_input_stream::<i32, _, _>(
                config,
                move |d: &[i32], _: &_| {
                    let f: Vec<f32> = d
                        .iter()
                        .map(|&s| (f64::from(s) / 2_147_483_648.0) as f32)
                        .collect();
                    push(&f);
                },
                err,
                None,
            ),
            other => {
                return Err(MicError::Other(format!(
                    "unsupported sample format {other}"
                )));
            }
        }
        .map_err(|e| mic_error(&e))?;
        stream.play().map_err(|e| mic_error(&e))?;
        Ok(stream)
    }

    /// Opens the microphone for `listen` and closes it: the check made
    /// when voice is turned on (on macOS the first open brings the
    /// terminal's permission prompt).
    pub fn check_mic(listen: Duration) -> Result<MicCheck, MicError> {
        let rec = Recorder::start()?;
        std::thread::sleep(listen);
        let audio = rec.finish();
        Ok(if audio.iter().any(|s| *s != 0.0) {
            MicCheck::Heard
        } else {
            MicCheck::Silent
        })
    }

    /// OpenAI's Whisper base.en, loaded once and kept for the session.
    pub struct Transcriber {
        ctx: whisper_rs::WhisperContext,
    }

    impl Transcriber {
        /// Loads the model at `path` (whisper.cpp's own log lines are
        /// silenced: they would land on the screen).
        pub fn load(path: &Path) -> Result<Transcriber, String> {
            whisper_rs::install_logging_hooks();
            let params = whisper_rs::WhisperContextParameters::default();
            let ctx = whisper_rs::WhisperContext::new_with_params(path, params)
                .map_err(|e| format!("the voice model did not load: {e}"))?;
            Ok(Transcriber { ctx })
        }

        /// The words in `audio` (mono, [`RATE`]), raw; see
        /// [`crate::text::clean`].
        pub fn transcribe(&self, audio: &[f32]) -> Result<String, String> {
            self.transcribe_as(audio, false)
        }

        /// [`Transcriber::transcribe`]; `partial` decodes one segment, for
        /// the words shown while talking.
        pub fn transcribe_as(&self, audio: &[f32], partial: bool) -> Result<String, String> {
            let mut state = self
                .ctx
                .create_state()
                .map_err(|e| format!("transcription failed: {e}"))?;
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(4) as i32;
            let mut p =
                whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
            p.set_language(Some("en"));
            p.set_translate(false);
            p.set_n_threads(threads);
            p.set_no_timestamps(true);
            // Each piece stands alone: no text carried from the last one.
            p.set_no_context(true);
            p.set_single_segment(partial);
            p.set_suppress_nst(true);
            p.set_print_special(false);
            p.set_print_progress(false);
            p.set_print_realtime(false);
            p.set_print_timestamps(false);
            // Whisper wants at least a second: a short take is padded
            // with silence.
            let mut audio = audio.to_vec();
            let min = RATE as usize + RATE as usize / 10;
            if audio.len() < min {
                audio.resize(min, 0.0);
            }
            state
                .full(p, &audio)
                .map_err(|e| format!("transcription failed: {e}"))?;
            let mut out = String::new();
            for seg in state.as_iter() {
                if let Ok(t) = seg.to_str_lossy() {
                    out.push_str(&t);
                }
            }
            Ok(out)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use std::path::Path;
    use std::time::Duration;

    use super::{MicCheck, MicError};

    /// No microphone in this build.
    pub struct Recorder;

    impl Recorder {
        pub fn start() -> Result<Recorder, MicError> {
            Err(MicError::Unavailable)
        }
        pub fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
        pub fn silent_for(&self) -> Duration {
            Duration::ZERO
        }
        pub fn full(&self) -> bool {
            true
        }
        pub fn finish(self) -> Vec<f32> {
            Vec::new()
        }
        pub fn audio_from(&self, _at: usize) -> Vec<f32> {
            Vec::new()
        }
    }

    pub fn check_mic(_listen: Duration) -> Result<MicCheck, MicError> {
        Err(MicError::Unavailable)
    }

    /// No speech engine in this build.
    pub struct Transcriber;

    impl Transcriber {
        pub fn load(_path: &Path) -> Result<Transcriber, String> {
            Err(crate::NOT_IN_BUILD.to_string())
        }
        pub fn transcribe(&self, _audio: &[f32]) -> Result<String, String> {
            Err(crate::NOT_IN_BUILD.to_string())
        }
        pub fn transcribe_as(&self, _audio: &[f32], _partial: bool) -> Result<String, String> {
            Err(crate::NOT_IN_BUILD.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_the_length_in_proportion() {
        let s: Vec<f32> = (0..48_000).map(|i| (i as f32 * 0.01).sin()).collect();
        let r = resample(&s, 48_000, RATE);
        assert_eq!(r.len(), 16_000);
        assert!((r[1] - s[3]).abs() < 1e-6);
        assert_eq!(resample(&s[..10], RATE, RATE).len(), 10);
        let m: Vec<f32> = mono(&[1.0, 0.0, 0.5, 0.5], 2).collect();
        assert_eq!(m, [0.5, 0.5]);
        assert!(rms(&[0.0; 8]) == 0.0 && rms(&[0.5; 8]) > SPEECH_RMS);
    }

    /// The real model on a WAV made with macOS `say`: run by hand with
    /// `GOVRUN_VOICE_TEST_MODEL=<model> cargo test -p govrun-voice -- --ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn the_real_model_transcribes_a_spoken_wav() {
        let model = std::env::var("GOVRUN_VOICE_TEST_MODEL").expect("GOVRUN_VOICE_TEST_MODEL");
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("say.wav");
        let ok = std::process::Command::new("say")
            .args(["-o"])
            .arg(&wav)
            .args([
                "--data-format=LEI16@16000",
                "Please run the unit tests and fix the failing one.",
            ])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let bytes = std::fs::read(&wav).unwrap();
        let audio = wav_pcm16(&bytes);
        let t = Transcriber::load(std::path::Path::new(&model)).unwrap();
        let raw = t.transcribe(&audio).unwrap();
        let text = crate::text::clean(&raw).unwrap_or_default();
        println!("TRANSCRIPT: {text}");
        let low = text.to_lowercase();
        assert!(low.contains("unit tests") && low.contains("fix"), "{text}");
    }

    /// Partial decode times for 5 s and 15 s of speech (printed; run by
    /// hand as above). The first decode warms the engine and is not timed.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn partial_decode_timing() {
        let model = std::env::var("GOVRUN_VOICE_TEST_MODEL").expect("GOVRUN_VOICE_TEST_MODEL");
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("long.wav");
        let words = "Please open the parser module, find the function that reads the \
            configuration file, and make it report the line number of the first error and the column. \
            After that, update the changelog with one short line about the fix. \
            Then add a test for a file with a missing closing bracket and run the whole \
            suite again before you tell me it is done.";
        let ok = std::process::Command::new("say")
            .arg("-o")
            .arg(&wav)
            .args(["--data-format=LEI16@16000", words])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let audio = wav_pcm16(&std::fs::read(&wav).unwrap());
        println!("clip: {:.1} s", audio.len() as f32 / RATE as f32);
        let at = std::time::Instant::now();
        crate::model::verify_file(std::path::Path::new(&model), &crate::model::PIN).unwrap();
        println!("TIMING verify: {} ms", at.elapsed().as_millis());
        let at = std::time::Instant::now();
        let t = Transcriber::load(std::path::Path::new(&model)).unwrap();
        println!("TIMING load: {} ms", at.elapsed().as_millis());
        for label in ["first", "warm"] {
            let at = std::time::Instant::now();
            let _ = t.transcribe_as(&audio[..RATE as usize * 2], true).unwrap();
            println!("TIMING {label} decode 2 s: {} ms", at.elapsed().as_millis());
        }
        for secs in [1usize, 5, 15] {
            let n = (RATE as usize * secs).min(audio.len());
            let at = std::time::Instant::now();
            let raw = t.transcribe_as(&audio[..n], true).unwrap();
            println!(
                "TIMING partial {secs} s: {} ms · {}",
                at.elapsed().as_millis(),
                crate::text::clean(&raw).unwrap_or_default()
            );
        }
        let at = std::time::Instant::now();
        let raw = t.transcribe(&audio).unwrap();
        println!(
            "TIMING final {:.1} s: {} ms · {}",
            audio.len() as f32 / RATE as f32,
            at.elapsed().as_millis(),
            crate::text::clean(&raw).unwrap_or_default()
        );
    }

    /// The `data` chunk of a 16-bit mono WAV as samples.
    #[cfg(target_os = "macos")]
    fn wav_pcm16(b: &[u8]) -> Vec<f32> {
        let mut i = 12;
        while i + 8 <= b.len() {
            let id = &b[i..i + 4];
            let n = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
            if id == b"data" {
                return b[i + 8..(i + 8 + n).min(b.len())]
                    .chunks_exact(2)
                    .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32_768.0)
                    .collect();
            }
            i += 8 + n + (n & 1);
        }
        Vec::new()
    }
}
