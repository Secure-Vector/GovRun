//! Writing GovRun's own files safely: a temporary file in the same
//! directory, then a rename, so a reader never sees half a file; a new
//! file is owner-only (0600) on Unix.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Makes each temporary name unique within the process, so two saves at
/// once never share, or remove, each other's temporary file.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_beside(path: &Path) -> (PathBuf, PathBuf) {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    (dir, tmp)
}

/// Writes the temporary file: 0600 on Unix, then `perms` if given.
/// `created` is set once the file exists because of this call.
fn write_temp(
    tmp: &Path,
    contents: &str,
    perms: Option<std::fs::Permissions>,
    created: &mut bool,
) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(tmp)?;
    *created = true;
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if let Some(p) = perms {
        std::fs::set_permissions(tmp, p)?;
    }
    Ok(())
}

/// Replaces `path` with `contents` atomically. A new file is owner-only
/// on Unix; an existing one keeps its permissions.
pub fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let (dir, tmp) = temp_beside(path);
    std::fs::create_dir_all(&dir)?;
    let existing = std::fs::metadata(path).ok().map(|m| m.permissions());
    let mut created = false;
    let r = write_temp(&tmp, contents, existing, &mut created)
        .and_then(|()| std::fs::rename(&tmp, path));
    // Only a temporary file this call created is ever removed.
    if r.is_err() && created {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Creates `path` with `contents` atomically, owner-only on Unix. An
/// existing file is left alone: `Ok(false)`.
pub fn create_atomic(path: &Path, contents: &str) -> std::io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    let (dir, tmp) = temp_beside(path);
    std::fs::create_dir_all(&dir)?;
    let mut created = false;
    let r = write_temp(&tmp, contents, None, &mut created).and_then(|()| {
        // A hard link never replaces a file that appeared meanwhile.
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(_) if !path.exists() => std::fs::rename(&tmp, path).map(|()| true),
            Err(_) => Ok(false),
        }
    });
    if created {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The SHA-256 of `bytes`, lowercase hex (64 characters).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_owner_only_never_clobbers_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("config.toml");
        assert!(create_atomic(&p, "a = 1\n").unwrap());
        assert!(!create_atomic(&p, "a = 2\n").unwrap());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        write_atomic(&p, "a = 3\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 3\n");
        let left = std::fs::read_dir(p.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "no temp file left");
    }

    #[test]
    fn two_saves_at_once_both_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.toml");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || write_atomic(&p, &format!("n = {i}\n")))
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
        assert!(std::fs::read_to_string(&p).unwrap().starts_with("n = "));
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp left"
        );
    }
}
