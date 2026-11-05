//! `write`: create or overwrite a file inside the workspace, atomically.

use std::sync::Arc;

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;

use super::atomic_write;
use crate::{
    Fence, Intent, Limits, Tool, ToolCall, ToolCx, ToolError, ToolKind, ToolOutcome, parse,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    path: String,
    content: String,
}

pub struct WriteTool {
    limits: Arc<Limits>,
}

impl WriteTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::write(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        let path = fence.resolve_write(&input.path)?;
        Ok(Intent {
            kind: ToolKind::Write,
            summary: format!(
                "write {} ({} lines, {} bytes)",
                fence.display(&path),
                input.content.lines().count(),
                input.content.len()
            ),
            paths: vec![path],
            writes: true,
            network: None,
            shape: None,
        })
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        let input: Input = parse(call)?;
        let path = cx.fence.resolve_write(&input.path)?;
        cx.check(&path)?;
        let shown = cx.fence.display(&path);
        let existed = match tokio::fs::metadata(&path).await {
            Ok(m) if m.is_dir() => {
                return Err(ToolError::BadInput(format!("{shown} is a folder")));
            }
            Ok(_) => true,
            Err(_) => false,
        };
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
            // The folders now exist: re-resolve so a link raced into place
            // cannot carry the write elsewhere.
            if cx.fence.resolve_write(&input.path)? != path {
                return Err(crate::FenceError::Changed(path).into());
            }
        }
        let target = path.clone();
        let bytes = input.content.clone().into_bytes();
        // The pre-image (or the mark that there was none) is kept before
        // the file changes; a file whose pre-image cannot be kept is
        // refused here, untouched.
        let change = {
            let (fence, p, s, a) = (cx.fence.clone(), path.clone(), shown.clone(), bytes.clone());
            tokio::task::spawn_blocking(move || {
                if !existed {
                    return crate::prepare_change(&fence, &p, &s, None, &a);
                }
                match crate::read_before(&fence, &p, &s)? {
                    Some(b) => crate::prepare_change(&fence, &p, &s, Some(&b), &a),
                    // No checkpoints this session and the file could not
                    // be read: changed, never mistaken for a new file.
                    None => Ok(crate::FileChange {
                        path: s,
                        note: "diff too large".to_string(),
                        kept_note: "no checkpoint (unreadable)".to_string(),
                        ..Default::default()
                    }),
                }
            })
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))??
        };
        let wrote = tokio::task::spawn_blocking(move || atomic_write(&target, &bytes))
            .await
            .map_err(|e| ToolError::Io(std::io::Error::other(e)))?;
        if let Err(e) = wrote {
            crate::unkeep(cx.fence, &change);
            return Err(e.into());
        }
        let verb = if existed { "overwrote" } else { "created" };
        let line = format!(
            "wrote {shown} ({} lines, {} bytes), {verb}",
            input.content.lines().count(),
            input.content.len()
        );
        let mut out = ToolOutcome::new(line.clone(), line);
        out.files_touched.push(path);
        out.change = Some(change);
        Ok(out)
    }
}
