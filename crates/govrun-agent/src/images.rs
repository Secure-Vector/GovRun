//! Images in the agent's context: the user's attachments, staged by the
//! pane and sent with the next turn's text, and images the `read` tool
//! returned. Both pass the same limits (most held at once, per session;
//! the oldest held gives way to a new one), are
//! audited (path, bytes, SHA-256, media type and source, never the bytes)
//! and are counted into the context estimate. An image read from the
//! repository is untrusted input: its result line is fenced and marked
//! like fetched content ([`crate::untrusted::fenced_image`]).

use govrun_context::{EntryId, EntryImage};
use govrun_provider::images::{Prepared, estimate_tokens};
use govrun_tools::images::{ImageMode, text_only_line};

use crate::Agent;
use crate::observer::NoteKind;

/// The user config's `[images]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageConfig {
    /// False turns off attachments and image reads.
    pub enabled: bool,
    /// The most images held in the conversation at once (`per_turn` in
    /// the user config): a new one makes the oldest give way.
    pub per_turn: u32,
    /// The most images sent in one session.
    pub per_session: u32,
}

/// The most image bytes one request carries (raw, before base64): under
/// Anthropic's 32 MB request cap with room for the text.
pub const SEND_BYTES_MAX: usize = 20_000_000;
/// The most image blocks one request carries (Bedrock's cap).
pub const SEND_BLOCKS_MAX: usize = 20;

/// Defaults: on, 5 held at once, 20 per session.
pub const PER_TURN: u32 = 5;
pub const PER_SESSION: u32 = 20;

impl Default for ImageConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            per_turn: PER_TURN,
            per_session: PER_SESSION,
        }
    }
}

impl From<&govrun_core::config::ImagesConfig> for ImageConfig {
    fn from(c: &govrun_core::config::ImagesConfig) -> Self {
        let d = ImageConfig::default();
        Self {
            enabled: c.enabled.unwrap_or(d.enabled),
            per_turn: c.per_turn.unwrap_or(d.per_turn),
            per_session: c.per_session.unwrap_or(d.per_session),
        }
    }
}

/// An image the user attached, already brought under the caps; `path` as
/// the chip and the audit name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedImage {
    pub path: String,
    pub prepared: Prepared,
}

/// The agent's image state.
#[derive(Debug, Clone, Default)]
pub(crate) struct ImageState {
    pub(crate) cfg: ImageConfig,
    /// Attachments waiting for the next turn.
    pub(crate) staged: Vec<StagedImage>,
    /// Images sent this session.
    pub(crate) sent: u32,
}

/// The notice when an image is over a limit.
pub fn over_limit_line(path: &str, per_turn: bool, limit: u32) -> String {
    let what = if per_turn { "held" } else { "per session" };
    format!(
        "image not sent: {path} · over the limit of {limit} images {what} ([images] in the user config)"
    )
}

impl Agent {
    /// True when the model in use takes images, as its provider serves
    /// it (the catalog's `vision`; Ollama's `vision` capability).
    pub fn takes_images(&self) -> bool {
        self.provider.model().vision
    }

    /// The image settings in use.
    pub fn image_config(&self) -> ImageConfig {
        self.images.cfg
    }

    /// Sets the user config's `[images]`, and with it how `read` treats
    /// image files.
    pub fn set_image_config(&mut self, cfg: ImageConfig) {
        self.images.cfg = cfg;
        self.sync_image_reads();
    }

    /// Tells `read` whether images are off, the model takes none, or it
    /// takes them.
    pub(crate) fn sync_image_reads(&self) {
        let mode = if !self.images.cfg.enabled {
            ImageMode::Off
        } else if self.takes_images() {
            ImageMode::Vision
        } else {
            ImageMode::TextOnly
        };
        self.toolbox.image_reads().set(mode, &self.model.id);
    }

    /// What a rebuilt agent (`/mode`, `/resume`) keeps: the settings and
    /// the session's count.
    pub fn carry_images(&mut self, old: &Agent) {
        self.images.sent = old.images.sent;
        self.set_image_config(old.images.cfg);
    }

    /// Attachments for the next turn (the pane prepared them).
    pub fn stage_images(&mut self, images: Vec<StagedImage>) {
        self.images.staged.extend(images);
    }

    /// Images sent this session.
    pub fn images_sent(&self) -> u32 {
        self.images.sent
    }

    /// Why one more image cannot be sent now (`used` already in the same
    /// message), or `None` when it can.
    pub(crate) fn image_limit(&self, path: &str, used: u32) -> Option<String> {
        let c = self.images.cfg;
        if used >= c.per_turn {
            Some(over_limit_line(path, true, c.per_turn))
        } else if self.images.sent >= c.per_session {
            Some(over_limit_line(path, false, c.per_session))
        } else {
            None
        }
    }

    /// The ledger form of a prepared image, its estimated tokens by the
    /// model's wire formula.
    pub(crate) fn entry_image(&self, name: &str, p: &Prepared) -> EntryImage {
        EntryImage {
            name: name.to_string(),
            mime: p.image.media.mime().to_string(),
            data: p.image.data.clone(),
            tokens: estimate_tokens(self.model.api.name(), p.width, p.height),
            dropped: false,
            room: false,
        }
    }

    /// Makes room for `incoming` new images under the most held: the
    /// oldest images in the conversation give way, each a hint.
    pub(crate) fn make_room_for_images(&mut self, incoming: usize) {
        let held = self.images.cfg.per_turn as usize;
        for name in self.ledger.make_room(held, incoming) {
            self.observer.note(
                NoteKind::Hint,
                &format!("image dropped to make room: {name} · {held} held at most ([images] in the user config)"),
            );
        }
    }

    /// Records one image in the audit and counts it.
    pub(crate) fn admit_image(&mut self, source: &str, path: &str, p: &Prepared) {
        self.gate.record_image(
            source,
            path,
            p.source_bytes as u64,
            &p.sha256,
            p.image.media.mime(),
        );
        self.images.sent = self.images.sent.saturating_add(1);
    }

    /// Sends the staged attachments with the user entry `id`: each within
    /// the limits is audited (source `user`) and attached; the rest are
    /// a notice each. Returns how many went.
    pub(crate) fn attach_staged(&mut self, id: EntryId) -> u32 {
        let staged = std::mem::take(&mut self.images.staged);
        let mut used = 0u32;
        let mut out: Vec<EntryImage> = Vec::new();
        for s in staged {
            if !self.images.cfg.enabled {
                self.observer.note(
                    NoteKind::Hint,
                    &format!(
                        "image not sent: {} · {}",
                        s.path,
                        govrun_tools::images::IMAGES_OFF
                    ),
                );
                continue;
            }
            if !self.takes_images() {
                self.observer.note(
                    NoteKind::Hint,
                    &format!("image not sent: {}", text_only_line(&self.model.id)),
                );
                continue;
            }
            if let Some(why) = self.image_limit(&s.path, used) {
                self.observer.note(NoteKind::Hint, &why);
                continue;
            }
            self.admit_image("user", &s.path, &s.prepared);
            out.push(self.entry_image(&s.path, &s.prepared));
            used += 1;
        }
        if !out.is_empty() {
            self.make_room_for_images(out.len());
            self.ledger.attach_images(id, out);
        }
        used
    }
}
