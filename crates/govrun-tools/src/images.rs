//! Whether `read` returns an image file as an image: off (the user
//! config's `[images] enabled = false`), text only (the model takes no
//! images) or on. The agent sets it when it starts and when the model
//! changes; every clone of a toolbox shares it.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use govrun_provider::images::{Caps, Prepared};

/// How `read` treats a png, jpeg, gif or webp file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageMode {
    /// Images are off in the user config: a one-line text result.
    Off,
    /// The model takes no images: a one-line text result naming it.
    #[default]
    TextOnly,
    /// The model takes images: the file is sent as an image block.
    Vision,
}

#[derive(Debug, Clone, Default)]
struct State {
    mode: ImageMode,
    model: String,
    caps: Option<Caps>,
}

/// The shared setting `read` consults.
#[derive(Debug, Clone, Default)]
pub struct ImageReads(Arc<RwLock<State>>);

impl ImageReads {
    /// Sets the mode and the model it is for (named in the text-only line).
    pub fn set(&self, mode: ImageMode, model: &str) {
        let mut s = self.0.write().unwrap_or_else(|e| e.into_inner());
        s.mode = mode;
        s.model = model.to_string();
    }

    /// Sets the caps images are brought under (default [`Caps::default`]).
    pub fn set_caps(&self, caps: Caps) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).caps = Some(caps);
    }

    pub fn mode(&self) -> ImageMode {
        self.0.read().unwrap_or_else(|e| e.into_inner()).mode
    }

    pub fn model(&self) -> String {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .model
            .clone()
    }

    pub fn caps(&self) -> Caps {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .caps
            .unwrap_or_default()
    }
}

/// An image a `read` returned: the file it came from and the image as
/// prepared for sending. The agent fences its text, counts it against the
/// limits, audits it and puts it in the context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolImage {
    pub path: PathBuf,
    pub prepared: Prepared,
}

/// The line a text-only model gets for an image (the same wording as a
/// refused attachment).
pub fn text_only_line(model: &str) -> String {
    let model = if model.is_empty() {
        "this model"
    } else {
        model
    };
    format!("{model} does not take images · /model picks one that does")
}

/// The line when images are off in the user config.
pub const IMAGES_OFF: &str = "images are off in the user config ([images] enabled = false)";
