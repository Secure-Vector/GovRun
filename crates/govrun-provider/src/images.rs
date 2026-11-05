//! Images sent to a model: what format a file is, how large it may be,
//! how it is brought under the caps, and what it costs in tokens.
//!
//! Every image passes [`prepare`] before it is sent: the long side at most
//! [`LONG_SIDE_MAX`] pixels (or a lower vendor cap) and the bytes at most
//! [`BYTES_MAX`]. Only png and jpeg are decoded and re-encoded (pure Rust,
//! the `image` crate, with decode limits so a crafted file cannot ask for
//! unbounded memory); a gif or webp over the caps is refused, never sent.

use std::io::Cursor;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::types::{Image, ImageMedia};

/// The longest side sent, in pixels.
pub const LONG_SIDE_MAX: u32 = 1568;

/// The most bytes one image may have when sent (3.75 MB, Bedrock's cap and
/// under every other provider's).
pub const BYTES_MAX: usize = 3_750_000;

/// The widest or tallest image decoded at all.
const DECODE_SIDE_MAX: u32 = 16_384;

/// The most memory one decode may take.
const DECODE_ALLOC_MAX: u64 = 512 * 1024 * 1024;

/// The caps one image is brought under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub long_side: u32,
    pub bytes: usize,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            long_side: LONG_SIDE_MAX,
            bytes: BYTES_MAX,
        }
    }
}

impl Caps {
    /// The caps with a vendor's own long-side cap, when it is lower.
    pub fn with_vendor_side(self, side: Option<u32>) -> Self {
        Self {
            long_side: side.map_or(self.long_side, |s| s.min(self.long_side)),
            ..self
        }
    }
}

/// Why an image could not be sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageError {
    #[error("not a png, jpeg, gif or webp image")]
    NotImage,
    #[error("the image could not be read: {0}")]
    Unreadable(String),
    #[error(
        "{media} images are sent as they are and this one is over the caps ({width}x{height}, {bytes} bytes)"
    )]
    OverCaps {
        media: &'static str,
        width: u32,
        height: u32,
        bytes: usize,
    },
}

/// An image ready to send, and what the audit and the chip say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub image: Image,
    pub width: u32,
    pub height: u32,
    /// Bytes of the file as read (before any resize).
    pub source_bytes: usize,
    /// SHA-256 of the file as read, lower-case hex.
    pub sha256: String,
    /// True when it was scaled down or re-encoded to fit the caps.
    pub resized: bool,
}

/// The format `bytes` hold, by their first bytes (never the file name).
pub fn sniff(bytes: &[u8]) -> Option<ImageMedia> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageMedia::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageMedia::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageMedia::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageMedia::Webp)
    } else {
        None
    }
}

/// True when the file name ends in an image extension the harness takes.
pub fn image_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|e| lower.ends_with(e))
}

/// SHA-256 of `bytes`, lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(DECODE_SIDE_MAX);
    l.max_image_height = Some(DECODE_SIDE_MAX);
    l.max_alloc = Some(DECODE_ALLOC_MAX);
    l
}

/// Width and height from the header, without decoding the pixels.
pub fn dimensions(bytes: &[u8], media: ImageMedia) -> Option<(u32, u32)> {
    match media {
        ImageMedia::Webp => webp_dimensions(bytes),
        _ => {
            let mut r = image::ImageReader::new(Cursor::new(bytes));
            r.set_format(match media {
                ImageMedia::Png => image::ImageFormat::Png,
                ImageMedia::Jpeg => image::ImageFormat::Jpeg,
                _ => image::ImageFormat::Gif,
            });
            r.limits(decode_limits());
            r.into_dimensions().ok()
        }
    }
}

/// A webp's size from its first chunk (VP8, VP8L or VP8X).
fn webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let chunk = b.get(12..16)?;
    let le16 = |i: usize| Some(u32::from(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?])));
    let le24 = |i: usize| {
        Some(u32::from_le_bytes([
            *b.get(i)?,
            *b.get(i + 1)?,
            *b.get(i + 2)?,
            0,
        ]))
    };
    match chunk {
        b"VP8 " => {
            // Frame tag (3 bytes) and start code (3 bytes), then 14-bit sizes.
            if b.get(23..26)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))
        }
        b"VP8L" => {
            if *b.get(20)? != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes([*b.get(21)?, *b.get(22)?, *b.get(23)?, *b.get(24)?]);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
        _ => None,
    }
}

/// `bytes` as an image within `caps`: as they are when they fit, else (png
/// and jpeg) scaled so the long side fits and re-encoded, then re-encoded
/// as jpeg at falling quality and smaller sizes until the bytes fit.
pub fn prepare(bytes: &[u8], caps: Caps) -> Result<Prepared, ImageError> {
    let media = sniff(bytes).ok_or(ImageError::NotImage)?;
    let (width, height) =
        dimensions(bytes, media).ok_or_else(|| ImageError::Unreadable("no size".into()))?;
    let sha256 = sha256_hex(bytes);
    let fits = width.max(height) <= caps.long_side && bytes.len() <= caps.bytes;
    if fits {
        return Ok(Prepared {
            image: Image {
                media,
                data: Arc::new(bytes.to_vec()),
            },
            width,
            height,
            source_bytes: bytes.len(),
            sha256,
            resized: false,
        });
    }
    if matches!(media, ImageMedia::Gif | ImageMedia::Webp) {
        return Err(ImageError::OverCaps {
            media: media.name(),
            width,
            height,
            bytes: bytes.len(),
        });
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes));
    reader.set_format(if media == ImageMedia::Png {
        image::ImageFormat::Png
    } else {
        image::ImageFormat::Jpeg
    });
    reader.limits(decode_limits());
    let decoded = reader
        .decode()
        .map_err(|e| ImageError::Unreadable(e.to_string()))?;
    let mut side = caps.long_side.min(width.max(height)).max(1);
    // Same format first, then jpeg at falling quality, then smaller.
    for _ in 0..8 {
        let scaled = if decoded.width().max(decoded.height()) > side {
            decoded.resize(side, side, image::imageops::FilterType::Triangle)
        } else {
            decoded.clone()
        };
        let mut tries: Vec<(ImageMedia, u8)> = Vec::new();
        if media == ImageMedia::Png {
            tries.push((ImageMedia::Png, 0));
        }
        tries.extend([85u8, 70, 55, 40].map(|q| (ImageMedia::Jpeg, q)));
        for (out_media, quality) in tries {
            let data = encode(&scaled, out_media, quality)?;
            if data.len() <= caps.bytes {
                return Ok(Prepared {
                    image: Image {
                        media: out_media,
                        data: Arc::new(data),
                    },
                    width: scaled.width(),
                    height: scaled.height(),
                    source_bytes: bytes.len(),
                    sha256,
                    resized: true,
                });
            }
        }
        side = (side * 3 / 4).max(1);
    }
    Err(ImageError::OverCaps {
        media: media.name(),
        width,
        height,
        bytes: bytes.len(),
    })
}

fn encode(
    img: &image::DynamicImage,
    media: ImageMedia,
    quality: u8,
) -> Result<Vec<u8>, ImageError> {
    let mut out = Cursor::new(Vec::new());
    let r = match media {
        ImageMedia::Jpeg => {
            let rgb = image::DynamicImage::ImageRgb8(img.to_rgb8());
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            rgb.write_with_encoder(enc)
        }
        _ => img.write_to(&mut out, image::ImageFormat::Png),
    };
    r.map_err(|e| ImageError::Unreadable(e.to_string()))?;
    Ok(out.into_inner())
}

/// Estimated input tokens for one `width` x `height` image, by the wire
/// protocol's own formula: Anthropic and Bedrock about w*h/750; OpenAI
/// 85 plus 170 per 512 px tile after its scaling; Google 258 per 768 px
/// tile. Ollama and others use the Anthropic formula. An estimate: the
/// provider's reported usage stays the billed figure.
pub fn estimate_tokens(api: &str, width: u32, height: u32) -> u32 {
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    match api {
        "openai" => {
            // Fit in 2048 square, then the short side to 768.
            let (mut w, mut h) = (w as f64, h as f64);
            let fit = (2048.0 / w.max(h)).min(1.0);
            w *= fit;
            h *= fit;
            let short = (768.0 / w.min(h)).min(1.0);
            w *= short;
            h *= short;
            let tiles = (w / 512.0).ceil() * (h / 512.0).ceil();
            85 + 170 * tiles as u32
        }
        "google" => {
            if w <= 384 && h <= 384 {
                258
            } else {
                (w.div_ceil(768) * h.div_ceil(768) * 258) as u32
            }
        }
        _ => (w * h).div_ceil(750).min(u64::from(u32::MAX)) as u32,
    }
}

/// An image as a Gemini `generateContent` part (`inline_data`).
pub fn gemini_part(img: &Image) -> Value {
    json!({ "inline_data": { "mime_type": img.media.mime(), "data": img.base64() } })
}

/// A byte count as the chip shows it: `412 KB`, `1.4 MB`.
pub fn size_label(bytes: usize) -> String {
    if bytes < 1000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

/// A token estimate as the chip shows it: `~640 tok`, `~1.2k tok`.
pub fn tokens_label(tokens: u32) -> String {
    if tokens < 1000 {
        format!("~{tokens} tok")
    } else {
        format!("~{:.1}k tok", f64::from(tokens) / 1000.0)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A solid png of `w` x `h`.
    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 7])
        });
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn sniff_reads_magic_bytes_not_names() {
        assert_eq!(sniff(&png(2, 2)), Some(ImageMedia::Png));
        assert_eq!(sniff(b"GIF89a...."), Some(ImageMedia::Gif));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageMedia::Webp));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageMedia::Jpeg));
        assert_eq!(sniff(b"hello"), None);
    }

    #[test]
    fn large_images_are_resized_under_the_caps() {
        // Long side over the cap: scaled to it, aspect kept.
        let big = png(3000, 1500);
        let p = prepare(&big, Caps::default()).unwrap();
        assert!(p.resized);
        assert_eq!(p.width.max(p.height), LONG_SIDE_MAX);
        assert_eq!(p.height, 784);
        assert!(p.image.data.len() <= BYTES_MAX);
        assert_eq!(p.source_bytes, big.len());
        assert_eq!(p.sha256, sha256_hex(&big));
        // Bytes over a small cap: re-encoded until they fit.
        let caps = Caps {
            long_side: LONG_SIDE_MAX,
            bytes: 20_000,
        };
        let p = prepare(&png(1200, 1200), caps).unwrap();
        assert!(p.image.data.len() <= 20_000, "{}", p.image.data.len());
        // A lower vendor cap wins.
        let p = prepare(&png(1000, 500), Caps::default().with_vendor_side(Some(800))).unwrap();
        assert_eq!((p.width, p.height), (800, 400));
        // One within the caps is sent as it is.
        let small = png(10, 10);
        let p = prepare(&small, Caps::default()).unwrap();
        assert!(!p.resized);
        assert_eq!(p.image.data.as_slice(), small.as_slice());
        // A webp over the caps is refused, not sent.
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
        webp.extend([0u8; 8]);
        webp.extend([0xff, 0x0f, 0x00, 0xff, 0x0f, 0x00]);
        assert!(matches!(
            prepare(&webp, Caps::default()),
            Err(ImageError::OverCaps { .. })
        ));
    }

    #[test]
    fn token_estimates_follow_each_vendor() {
        assert_eq!(estimate_tokens("anthropic", 1000, 750), 1000);
        assert_eq!(estimate_tokens("bedrock", 1000, 750), 1000);
        assert_eq!(estimate_tokens("openai", 512, 512), 255);
        assert_eq!(estimate_tokens("google", 300, 300), 258);
        assert_eq!(tokens_label(1200), "~1.2k tok");
        assert_eq!(size_label(412_000), "412 KB");
    }
}
