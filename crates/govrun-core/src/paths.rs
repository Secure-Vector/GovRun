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
