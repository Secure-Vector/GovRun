//! `read`: numbered text, an outline for long files, or a range.

use std::sync::Arc;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;

use super::{floor_boundary, is_binary};
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, outline, parse,
};

/// Files larger than `read_max_bytes` times this are refused outright.
const HARD_FACTOR: usize = 64;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    start: Option<u32>,
    end: Option<u32>,
}

/// A path under the workspace's spill folder that is not on disk (a
/// stub from before spills went into session folders, or a path the
/// model shortened) read from the session folder that holds that key,
/// when one does. Anything else, or a key no folder holds, stays as is.
/// The result is still a path inside the workspace, checked and audited
/// like any read.
fn spill_fallback(fence: &Fence, path: std::path::PathBuf) -> std::path::PathBuf {
    if std::fs::symlink_metadata(&path).is_ok() {
        return path;
    }
    let root = fence.workspace().join(govrun_context::SPILL_DIR);
    let flat = crate::fence::path_within(&path, &root, cfg!(windows))
        .filter(|rel| rel.components().count() <= 2);
    let key = flat
        .as_deref()
        .filter(|_| path.extension().is_some_and(|e| e == "txt"))
        .and_then(|_| path.file_stem())
        .and_then(|k| k.to_str());
    key.and_then(|k| govrun_context::find_spill(&root, None, k))
        .unwrap_or(path)
}

pub struct ReadTool {
    limits: Arc<Limits>,
    images: crate::images::ImageReads,
}

impl ReadTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self {
            limits,
            images: crate::images::ImageReads::default(),
        }
    }

    /// Reads image files as this setting says.
    pub fn with_images(mut self, images: crate::images::ImageReads) -> Self {
        self.images = images;
        self
    }

    /// A png, jpeg, gif or webp file (by its bytes): an image when the
    /// model takes images, else one line saying why it was not sent.
    fn image(
        &self,
        path: &std::path::Path,
        shown: &str,
        bytes: &[u8],
        media: govrun_provider::ImageMedia,
    ) -> ToolOutcome {
        use crate::images::{IMAGES_OFF, ImageMode, ToolImage, text_only_line};
        let kind = media.name();
        let line = |why: String| {
            ToolOutcome::new(
                format!("{shown} is a {kind} image, not sent: {why}"),
                format!("read {shown} ({kind} image, not sent)"),
            )
        };
        match self.images.mode() {
            ImageMode::Off => line(IMAGES_OFF.to_string()),
            ImageMode::TextOnly => line(text_only_line(&self.images.model())),
            ImageMode::Vision => {
                match govrun_provider::images::prepare(bytes, self.images.caps()) {
                    Ok(p) => {
                        let mut pairs: Vec<(&str, serde_json::Value)> = vec![
                            ("file", shown.into()),
                            ("image", kind.into()),
                            ("size", format!("{}x{}", p.width, p.height).into()),
                            ("bytes", bytes.len().into()),
                        ];
                        if p.resized {
                            pairs.push(("sent", "scaled down to fit the image caps".into()));
                        }
                        let text = format!(
                            "{}\nThe image follows this result.",
                            govrun_toon::inline(&pairs)
                        );
                        let mut out = ToolOutcome::new(
                            text,
                            format!("read {shown} ({kind} image, {}x{})", p.width, p.height),
                        );
                        out.image = Some(ToolImage {
                            path: path.to_path_buf(),
                            prepared: p,
                        });
                        out
                    }
                    Err(e) => line(e.to_string()),
                }
            }
        }
    }
}

/// Lines `from..=to` (1-based) with a right-aligned number gutter, stopping at
/// `max_bytes` (never inside a character). Returns the text and the last line shown.
pub(crate) fn numbered(
    lines: &[&str],
    from: usize,
    to: usize,
    max_bytes: usize,
) -> (String, usize) {
    let width = to.to_string().len();
    let mut out = String::new();
    let mut last = from.saturating_sub(1);
    for n in from..=to {
        let row = format!("{n:>width$}│{}\n", lines[n - 1]);
        if out.len() + row.len() > max_bytes {
            if last < from {
                // A single huge line: show what fits.
                let cut = floor_boundary(&row, max_bytes.saturating_sub(out.len()));
                out.push_str(&row[..cut]);
                out.push('\n');
                last = n;
            }
            break;
        }
        out.push_str(&row);
        last = n;
    }
    (out, last)
}

/// The one-line TOON header above a read: `file: p, lines: a-b, total: n`
/// plus any extra pairs.
fn header(file: &str, lines: String, total: usize, extra: &[(&str, serde_json::Value)]) -> String {
    let mut pairs = vec![
        ("file", serde_json::Value::from(file)),
        ("lines", serde_json::Value::from(lines)),
        ("total", serde_json::Value::from(total)),
    ];
    pairs.extend(extra.iter().cloned());
    let mut h = govrun_toon::inline(&pairs);
    h.push('\n');
    h
}

fn ext_of(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::read(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let path = spill_fallback(fence, fence.resolve(&input.path)?);
        let range = match (input.start, input.end) {
            (None, None) => String::new(),
            (s, e) => format!(
                " {}-{}",
                s.unwrap_or(1),
                e.map(|e| e.to_string()).unwrap_or_default()
            ),
        };
        Ok(Intent {
            kind: ToolKind::Read,
            summary: format!("read {}{range}", fence.display(&path)),
            paths: vec![path],
            writes: false,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let mut note = None;
        let mut out = self.read_file(call, cx, &mut note).await?;
        if let Some(n) = note {
            out.text = format!("note: {n}\n{}", out.text);
        }
        Ok(out)
    }
}

impl ReadTool {
    async fn read_file(
        &self,
        call: &ToolCall,
        cx: &ToolCx<'_>,
        note: &mut Option<String>,
    ) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let path = spill_fallback(cx.fence, cx.fence.resolve(&input.path)?);
        cx.check(&path)?;
        let shown = cx.fence.display(&path);
        let meta = match tokio::fs::metadata(&path).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::NotFound(path));
            }
            Err(e) => return Err(e.into()),
        };
        if meta.is_dir() {
            // A folder: its entries, one level, instead of an error.
            // Models ask to "read" a folder all the time.
            let (text, n) = folder_listing(&path, &shown);
            return Ok(ToolOutcome::new(
                text,
                format!("read {shown} (folder, {n} entries)"),
            ));
        }
        if !meta.is_file() {
            return Err(ToolError::BadInput(format!(
                "{shown} is not a regular file (pipe, socket or device)"
            )));
        }
        let size = meta.len() as usize;
        let hard = cx.limits.read_max_bytes.saturating_mul(HARD_FACTOR);
        if size > hard {
            return Err(ToolError::TooLarge {
                bytes: size,
                cap: hard,
            });
        }
        let bytes = tokio::fs::read(&path).await?;
        if let Some(media) = govrun_provider::images::sniff(&bytes) {
            return Ok(self.image(&path, &shown, &bytes, media));
        }
        if is_binary(&bytes) {
            let text = govrun_toon::inline(&[
                ("file", shown.as_str().into()),
                ("binary", true.into()),
                ("bytes", bytes.len().into()),
            ]);
            return Ok(ToolOutcome::new(
                text,
                format!("read {shown} (binary, {} bytes)", bytes.len()),
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        if crate::notebook::is_ipynb(&path) {
            match crate::notebook::Notebook::parse(&text) {
                Ok(nb) => {
                    return crate::notebook::read(
                        &nb,
                        &shown,
                        input.start,
                        input.end,
                        bytes.len(),
                        cx.limits,
                    );
                }
                Err(why) => *note = Some(format!("not read as a notebook ({why}); raw file shown")),
            }
        }
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let cap = cx.limits.read_max_bytes;
        let window = cx.limits.read_window_lines.max(1);

        if total == 0 {
            return Ok(ToolOutcome::new(
                header(&shown, "0-0".into(), 0, &[]),
                format!("read {shown} (empty)"),
            ));
        }

        if input.start.is_some() || input.end.is_some() {
            let from = input.start.unwrap_or(1).max(1) as usize;
            if from > total {
                return Err(ToolError::BadInput(format!(
                    "start {from} is past the end ({total} lines)"
                )));
            }
            let to = input
                .end
                .map(|e| e as usize)
                .unwrap_or(from + window - 1)
                .clamp(from, total);
            let (body, last) = numbered(&lines, from, to, cap);
            let extra: Vec<(&str, serde_json::Value)> = if last < to {
                vec![
                    ("next", (last + 1).into()),
                    ("stopped", format!("{cap} bytes").into()),
                ]
            } else {
                Vec::new()
            };
            let text = header(&shown, format!("{from}-{last}"), total, &extra) + &body;
            return Ok(ToolOutcome::new(
                text,
                format!("read {shown} {from}-{last} of {total}"),
            ));
        }

        if total <= cx.limits.outline_threshold_lines && bytes.len() <= cap {
            let (body, _) = numbered(&lines, 1, total, usize::MAX);
            return Ok(ToolOutcome::new(
                header(&shown, format!("1-{total}"), total, &[]) + &body,
                format!("read {shown} 1-{total} of {total}"),
            ));
        }

        let (win, last) = numbered(&lines, 1, window.min(total), cap);
        let mut body = header(
            &shown,
            format!("1-{last}"),
            total,
            &[
                ("bytes", bytes.len().into()),
                (
                    "long",
                    "outline, then the first lines; ask for a range with start and end".into(),
                ),
            ],
        );
        body.push_str(&outline::toon(&ext_of(&path), &text));
        body.push_str(&win);
        Ok(ToolOutcome::new(
            body,
            format!("read {shown} (outline) 1-{last} of {total}"),
        ))
    }
}

/// The most entries a folder listing shows.
const FOLDER_ENTRIES: usize = 200;

/// One level of `path`: names sorted, folders first with a trailing `/`,
/// capped at [`FOLDER_ENTRIES`]. Returns the text and the entry count.
fn folder_listing(path: &std::path::Path, shown: &str) -> (String, usize) {
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(format!("{name}/")),
                _ => files.push(name),
            }
        }
    }
    dirs.sort();
    files.sort();
    let total = dirs.len() + files.len();
    let mut out = format!("{shown} is a folder with {total} entries (one level):\n");
    for name in dirs.iter().chain(files.iter()).take(FOLDER_ENTRIES) {
        out.push_str(name);
        out.push('\n');
    }
    if total > FOLDER_ENTRIES {
        out.push_str(&format!(
            "… {} more; use glob with a pattern to narrow it\n",
            total - FOLDER_ENTRIES
        ));
    }
    out.push_str("Use read on a file inside it, or glob/grep with this folder as `path`.\n");
    (out, total)
}
