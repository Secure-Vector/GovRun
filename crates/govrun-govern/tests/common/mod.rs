#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use govrun_tools::{Intent, Shape, ToolKind, ToolOutcome};

pub fn bash(ws: &Path, command: &str) -> Intent {
    let shape = Shape::of_in(command, ws, ws);
    Intent {
        kind: ToolKind::Bash,
        paths: vec![ws.to_path_buf()],
        writes: true,
        network: None,
        summary: format!("bash · {}", shape.summary),
        shape: Some(shape),
    }
}

pub fn change(kind: ToolKind, path: PathBuf) -> Intent {
    Intent {
        kind,
        summary: format!("{} {}", kind.name(), path.display()),
        paths: vec![path],
        writes: true,
        network: None,
        shape: None,
    }
}

pub fn read(path: PathBuf) -> Intent {
    Intent {
        kind: ToolKind::Read,
        summary: format!("read {}", path.display()),
        paths: vec![path],
        writes: false,
        network: None,
        shape: None,
    }
}

pub fn fetch(url: &str, host: &str) -> Intent {
    Intent {
        kind: ToolKind::Fetch,
        summary: format!("fetch {url}"),
        paths: Vec::new(),
        writes: false,
        network: Some(host.to_string()),
        shape: None,
    }
}

pub fn outcome(summary: &str) -> ToolOutcome {
    ToolOutcome {
        text: summary.to_string(),
        summary: summary.to_string(),
        files_touched: Vec::new(),
        bytes: summary.len(),
        duration: Duration::ZERO,
        redactions: 0,
        shape: None,
        redirects: Vec::new(),
        change: None,
        image: None,
    }
}

pub fn touched(summary: &str, path: PathBuf) -> ToolOutcome {
    let mut o = outcome(summary);
    o.files_touched.push(path);
    o
}
