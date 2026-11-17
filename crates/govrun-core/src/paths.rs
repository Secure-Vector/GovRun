//! Where GovRun keeps its files, per platform, in one place.
//!
//! | | config (`config.toml`) | data (audit, tasks, sessions of the launcher) |
//! |---|---|---|
//! | Linux | `~/.config/govrun` | `~/.local/share/govrun` |
//! | macOS | `~/Library/Application Support/govrun` | `~/Library/Application Support/govrun` |
//! | Windows | `%APPDATA%\govrun` | `%LOCALAPPDATA%\govrun` |
//!
//! `GOVRUN_HOME`, when set to an absolute path outside the current
//! workspace, replaces both. A relative value, or one inside the workspace
//! (where the model's tools could write the config or the audit trail), is
//! ignored and [`home_problem`] says why, for `doctor`.

use std::path::{Path, PathBuf};

/// The override variable.
pub const HOME_VAR: &str = "GOVRUN_HOME";

/// `GOVRUN_HOME` as a path, when set, absolute and outside the current
/// workspace.
pub fn home_override() -> Option<PathBuf> {
    let raw = std::env::var_os(HOME_VAR).filter(|v| !v.is_empty())?;
    let cwd = std::env::current_dir().ok();
    check_home(Path::new(&raw), cwd.as_deref()).ok()
}

/// The user's home folder: `HOME`, else `USERPROFILE` (Windows sets only
/// that one unless a Unix-style shell started GovRun). See [`home_from`].
pub fn user_home() -> Option<PathBuf> {
    home_from(
        std::env::var("HOME").ok().as_deref(),
        std::env::var("USERPROFILE").ok().as_deref(),
        cfg!(windows),
    )
}

/// The home folder from `HOME` and `USERPROFILE`: the first one that is an
/// absolute path. On Windows (`windows`) a `HOME` a Unix-style shell set
/// (`/c/Users/u`) is read as the drive path it names ([`drive_mount`]);
/// one with no drive that names none is skipped for `USERPROFILE`.
pub fn home_from(home: Option<&str>, profile: Option<&str>, windows: bool) -> Option<PathBuf> {
    let absolute = |v: &str| {
        if windows {
            let b = v.as_bytes();
            (b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/'))
                || v.starts_with(r"\\")
        } else {
            v.starts_with('/')
        }
    };
    let home = home.filter(|v| !v.is_empty()).and_then(|v| {
        if absolute(v) {
            Some(PathBuf::from(v))
        } else if windows {
            drive_mount(v)
        } else {
            None
        }
    });
    home.or_else(|| {
        profile
            .filter(|v| !v.is_empty() && absolute(v))
            .map(PathBuf::from)
    })
}

/// The drive path a Unix-style shell on Windows (Git Bash, MSYS2,
/// Cygwin) means by a drive mount: `/c/Users/u` and `/cygdrive/c/Users/u`
/// are `C:\Users\u`, `/c` is `C:\`. `None` for any other text. Read from
/// the text alone, the same on every platform.
pub fn drive_mount(text: &str) -> Option<PathBuf> {
    let rest = text.strip_prefix('/')?;
    let rest = match rest.get(..9) {
        Some(c) if c.eq_ignore_ascii_case("cygdrive/") => &rest[9..],
        _ => rest,
    };
    let mut chars = rest.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    let after = chars.as_str();
    if !(after.is_empty() || after.starts_with(['/', '\\'])) {
        return None;
    }
    let tail = after.trim_start_matches(['/', '\\']).replace('/', "\\");
    Some(PathBuf::from(format!(
        "{}:\\{tail}",
        letter.to_ascii_uppercase()
    )))
}

/// The folder under the temp folder for the caches sensor tools write
/// (byte code, mypy, ruff): `govrun-sensor-cache-<uid>` (Unix: the home
/// folder's owner), else the user's name.
pub fn sensor_cache_dir() -> PathBuf {
    #[cfg(unix)]
    let who = {
        use std::os::unix::fs::MetadataExt;
        std::env::var_os("HOME")
            .and_then(|h| std::fs::metadata(h).ok())
            .map(|m| m.uid().to_string())
    };
    #[cfg(not(unix))]
    let who: Option<String> = None;
    let who = who
        .or_else(|| {
            std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .ok()
        })
        .map(|w| {
            w.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "user".to_string());
    std::env::temp_dir().join(format!("govrun-sensor-cache-{who}"))
}

/// The folder under the temp folder language servers keep their caches
/// in (`XDG_CACHE_HOME`, `GOCACHE`).
pub fn lsp_cache_dir() -> PathBuf {
    std::env::temp_dir().join("govrun-lsp")
}

/// The name of the session sockets' short folder in the temp folder:
/// `govrun-<uid>` on Unix, `govrun-user` elsewhere.
pub fn socket_fallback_name() -> String {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    let who = unsafe { libc::geteuid() }.to_string();
    #[cfg(not(unix))]
    let who = "user".to_string();
    format!("govrun-{who}")
}

/// The folders under the temp folder the harness itself writes and runs
/// from: the sensor and language-server caches and the session sockets'
/// short folders (`<temp>/govrun-<uid>`, and `/tmp/govrun-<uid>` on Unix).
/// A tool call never writes them.
pub fn harness_temp_dirs() -> Vec<PathBuf> {
    let mut out = vec![
        sensor_cache_dir(),
        lsp_cache_dir(),
        std::env::temp_dir().join(socket_fallback_name()),
    ];
    if cfg!(unix) {
        out.push(Path::new("/tmp").join(socket_fallback_name()));
    }
    out
}

/// Why `GOVRUN_HOME` is ignored, when it is set and ignored.
pub fn home_problem() -> Option<String> {
    let raw = std::env::var_os(HOME_VAR).filter(|v| !v.is_empty())?;
    let cwd = std::env::current_dir().ok();
    check_home(Path::new(&raw), cwd.as_deref()).err()
}

/// `home` when usable as GovRun's home from `workspace`: absolute, and
/// neither inside the workspace nor containing it.
pub fn check_home(home: &Path, workspace: Option<&Path>) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err(format!(
            "{HOME_VAR}={} is ignored: it must be an absolute path",
            home.display()
        ));
    }
    let real = |p: &Path| real_path(&lexical(p));
    let h = real(home);
    if let Some(ws) = workspace {
        let w = real(ws);
        if h.starts_with(&w) || w.starts_with(&h) {
            return Err(format!(
                "{HOME_VAR}={} is ignored: it overlaps the workspace {}, where the agent can write",
                home.display(),
                ws.display()
            ));
        }
    }
    Ok(home.to_path_buf())
}

/// `p` with its longest existing ancestor canonicalised (links and
/// `/var` style aliases resolved) and the rest appended.
fn real_path(p: &Path) -> PathBuf {
    for anc in p.ancestors() {
        if let Ok(c) = std::fs::canonicalize(anc) {
            let rest = p.strip_prefix(anc).unwrap_or(Path::new(""));
            return c.join(rest);
        }
    }
    p.to_path_buf()
}

/// `p` with `.` and `..` resolved without touching the disk.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The config folder given an override and the platform's config root.
pub fn config_dir_from(home: Option<PathBuf>, platform: Option<PathBuf>) -> Option<PathBuf> {
    home.or_else(|| platform.map(|d| d.join("govrun")))
}

/// The data folder given an override and the platform's local data root.
pub fn data_dir_from(home: Option<PathBuf>, platform: Option<PathBuf>) -> Option<PathBuf> {
    home.or_else(|| platform.map(|d| d.join("govrun")))
}

/// Where `config.toml` lives.
pub fn config_dir() -> Option<PathBuf> {
    config_dir_from(home_override(), dirs::config_dir())
}

/// Where the audit trail, launcher tasks and engine assets live.
pub fn data_dir() -> Option<PathBuf> {
    data_dir_from(home_override(), dirs::data_local_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_harness_temp_folders_sit_in_the_temp_folder_by_name() {
        let dirs = harness_temp_dirs();
        let tmp = std::env::temp_dir();
        let names: Vec<String> = dirs
            .iter()
            .filter(|d| d.parent() == Some(tmp.as_path()) || d.starts_with("/tmp"))
            .map(|d| d.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with("govrun-sensor-cache-")),
            "{names:?}"
        );
        assert!(names.iter().any(|n| n == "govrun-lsp"), "{names:?}");
        assert!(
            names.iter().any(|n| *n == socket_fallback_name()),
            "{names:?}"
        );
        assert!(dirs.contains(&sensor_cache_dir()) && dirs.contains(&lsp_cache_dir()));
    }

    #[test]
    fn a_drive_mount_is_the_drive_path_it_names() {
        let p = |s: &str| drive_mount(s).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(
            p("/c/Users/u/.bashrc").as_deref(),
            Some(r"C:\Users\u\.bashrc")
        );
        assert_eq!(p("/cygdrive/d/x").as_deref(), Some(r"D:\x"));
        assert_eq!(p("/C").as_deref(), Some(r"C:\"));
        for s in ["/cc/x", "/tmp/x", "c/x", "/1/x", "//c/x", "/", ""] {
            assert_eq!(p(s), None, "{s}");
        }
    }

    #[test]
    fn the_home_folder_is_an_absolute_value_or_a_drive_mount() {
        let h = |home, profile, windows| home_from(home, profile, windows);
        assert_eq!(
            h(Some("/home/u"), None, false),
            Some(PathBuf::from("/home/u"))
        );
        // Relative or empty: skipped.
        assert_eq!(h(Some("u"), Some("/p"), false), Some(PathBuf::from("/p")));
        assert_eq!(h(Some(""), None, false), None);
        // Windows: a shell's `/c/...` is the drive path; a rooted value
        // with no drive that is no mount falls back to `USERPROFILE`.
        assert_eq!(
            h(Some("/c/Users/u"), Some(r"C:\Users\p"), true),
            Some(PathBuf::from(r"C:\Users\u"))
        );
        assert_eq!(
            h(Some("/home/u"), Some(r"C:\Users\p"), true),
            Some(PathBuf::from(r"C:\Users\p"))
        );
        assert_eq!(
            h(Some(r"D:\h"), Some(r"C:\Users\p"), true),
            Some(PathBuf::from(r"D:\h"))
        );
        assert_eq!(h(None, Some(r"\Users\p"), true), None);
    }

    #[test]
    fn the_override_wins_and_is_used_as_is() {
        let home = Some(PathBuf::from("/tmp/gr"));
        assert_eq!(
            config_dir_from(home.clone(), Some("/x".into())),
            Some(PathBuf::from("/tmp/gr"))
        );
        assert_eq!(data_dir_from(home, None), Some(PathBuf::from("/tmp/gr")));
        assert_eq!(
            data_dir_from(None, Some("/d".into())),
            Some(PathBuf::from("/d").join("govrun"))
        );
    }

    #[test]
    fn a_relative_or_workspace_home_is_refused() {
        let ws = std::env::temp_dir().join("govrun-ws-check");
        std::fs::create_dir_all(&ws).unwrap();
        let e = check_home(Path::new("gr"), Some(&ws)).unwrap_err();
        assert!(e.contains("absolute"), "{e}");
        let e = check_home(&ws.join(".govrun-home"), Some(&ws)).unwrap_err();
        assert!(e.contains("overlaps the workspace"), "{e}");
        let e = check_home(&ws.join("sub").join(".."), Some(&ws)).unwrap_err();
        assert!(e.contains("overlaps"), "{e}");
        let parent = ws.parent().unwrap();
        assert!(
            check_home(parent, Some(&ws)).is_err(),
            "a home containing the workspace"
        );
        let away = std::env::temp_dir().join("govrun-home-elsewhere");
        assert_eq!(check_home(&away, Some(&ws)), Ok(away.clone()));
        assert_eq!(check_home(&away, None), Ok(away));
    }

    #[test]
    fn paths_per_platform() {
        let config = config_dir_from(None, dirs::config_dir()).expect("a config root");
        let data = data_dir_from(None, dirs::data_local_dir()).expect("a data root");
        let tail = |p: &PathBuf, n: usize| -> Vec<String> {
            let parts: Vec<String> = p
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            parts[parts.len().saturating_sub(n)..].to_vec()
        };
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                tail(&config, 3),
                ["Library", "Application Support", "govrun"]
            );
            assert_eq!(tail(&data, 3), ["Library", "Application Support", "govrun"]);
        }
        #[cfg(target_os = "linux")]
        {
            // XDG variables may move these; the defaults are checked when unset.
            if std::env::var_os("XDG_CONFIG_HOME").is_none() {
                assert_eq!(tail(&config, 2), [".config", "govrun"]);
            }
            if std::env::var_os("XDG_DATA_HOME").is_none() {
                assert_eq!(tail(&data, 3), [".local", "share", "govrun"]);
            }
        }
        #[cfg(windows)]
        {
            assert_eq!(tail(&config, 3), ["AppData", "Roaming", "govrun"]);
            assert_eq!(tail(&data, 3), ["AppData", "Local", "govrun"]);
        }
        let _ = (tail, config, data);
    }
}
