//! Voice input for the GovRun harness: hold Space, speak, and the words
//! land in the input. Speech is turned into text on this machine by
//! OpenAI's Whisper base.en model, run by whisper.cpp built into the
//! binary. Audio stays in memory and is dropped after each transcription:
//! it is never written to disk or sent anywhere.
//!
//! - [`model`]: the model file, pinned by its SHA-256: download (only
//!   after an explicit yes), install from a file, verify, remove.
//! - [`hold`]: telling a held Space (key repeats) from typed spaces.
//! - [`text`]: what a transcription becomes in the input.
//! - [`engine`]: the microphone and the transcription (macOS in this
//!   version; elsewhere every call says voice is not in this build).

pub mod engine;
pub mod hold;
pub mod live;
pub mod model;
pub mod text;

/// Whether this build carries the microphone and the speech engine.
pub const AVAILABLE: bool = cfg!(target_os = "macos");

/// What a build without voice says.
pub const NOT_IN_BUILD: &str = "voice is not in this build yet (macOS only for now)";
