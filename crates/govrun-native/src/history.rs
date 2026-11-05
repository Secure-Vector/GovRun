//! The typed-input history, kept per repository in `.govrun/history`:
//! one line per entry, newest last, 500 at most, never a secret.

use std::path::{Path, PathBuf};

/// Entries kept, on disk and in memory.
pub const MAX: usize = 500;

fn file(root: &Path) -> PathBuf {
    root.join(".govrun").join("history")
}

/// Whether a sent line may be remembered: not empty, not a bare `!`, and nothing the secret scrub would change.
pub fn storable(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t != "!" && govrun_observer::redact(line) == line
}

/// The saved entries, oldest first (empty when there is no file).
pub fn load(root: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(file(root)).unwrap_or_default();
    let mut v: Vec<String> = text
        .lines()
        .filter(|l| storable(l))
        .map(str::to_string)
        .collect();
    if v.len() > MAX {
        v.drain(..v.len() - MAX);
    }
    v
}

/// Write the whole list (already capped), mode 0600.
pub fn save(root: &Path, entries: &[String]) {
    let path = file(root);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A file line is one entry: multi-line input stays in memory only.
    let one: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .filter(|l| !l.contains(['\n', '\r']))
        .collect();
    let mut body = one.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            let _ = f.write_all(body.as_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::write(&path, body);
    }
}

/// Empty the file.
pub fn clear(root: &Path) {
    if file(root).exists() {
        save(root, &[]);
    }
}
