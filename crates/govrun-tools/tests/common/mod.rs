#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use govrun_context::MemSpill;
use govrun_tools::{Fence, Limits, ToolCall, Toolbox};
use serde_json::Value;
use tempfile::TempDir;

pub fn call(name: &str, input: Value) -> ToolCall {
    ToolCall {
        id: format!("call-{name}"),
        name: name.to_string(),
        input,
    }
}

pub fn toolbox_with(dir: &Path, limits: Limits) -> (Toolbox, Arc<MemSpill>) {
    let spill = Arc::new(MemSpill::default());
    let fence = Fence::new(dir).expect("fence");
    (Toolbox::new(limits, fence, spill.clone()), spill)
}

pub fn setup() -> (TempDir, Toolbox) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (tb, _) = toolbox_with(dir.path(), Limits::default());
    (dir, tb)
}

pub fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, content).expect("write");
}
