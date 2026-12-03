//! Reads outside the workspace: which folder the harness may offer the
//! user for this session, and which it never offers. A refused read of a
//! file outside the workspace (and outside the readable folders) asks
//! the user, in every mode, whether its folder may be read for the rest
//! of the session; a yes adds it to the fence's grants (never saved).

use std::path::{Component, Path, PathBuf};

/// Folders below these never get offered, wherever they sit.
const NEVER_PARTS: &[&[&str]] = &[
    &[".ssh"],
    &[".gnupg"],
    &[".aws"],
    &[".azure"],
    &[".config", "gcloud"],
    &[".config", "gh"],
    &[".kube"],
    &[".docker"],
    &["Library", "Keychains"],
    &["Library", "Application Support", "Google", "Chrome"],
    &["Library", "Application Support", "Firefox"],
    &["Library", "Application Support", "BraveSoftware"],
    &["Library", "Application Support", "Microsoft Edge"],
    &["Library", "Application Support", "Chromium"],
    &["Library", "Application Support", "Arc"],
    &["Library", "Application Support", "Vivaldi"],
    &["Library", "Application Support", "com.operasoftware.Opera"],
    &["Library", "Safari"],
    &["Library", "Cookies"],
    &[".mozilla"],
    &[".config", "google-chrome"],
    &[".config", "chromium"],
    &[".config", "BraveSoftware"],
    &[".config", "microsoft-edge"],
    &[".config", "vivaldi"],
    &[".config", "opera"],
    &[".var", "app", "com.google.Chrome"],
    &[".var", "app", "org.chromium.Chromium"],
    &[".var", "app", "org.mozilla.firefox"],
    &["AppData", "Local", "Google", "Chrome"],
    &["AppData", "Local", "Chromium"],
    &["AppData", "Local", "Microsoft", "Edge"],
    &["AppData", "Local", "BraveSoftware"],
    &["AppData", "Roaming", "Mozilla"],
    &["AppData", "Roaming", "gcloud"],
    &["AppData", "Roaming", "Opera Software"],
    &["AppData", "Local", "Vivaldi"],
    &["Arc", "User Data"],
];

fn contains_run(path: &Path, run: &[&str]) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    parts.windows(run.len()).any(|w| {
        w.iter()
            .zip(run)
            .all(|(a, b)| govrun_govern::floor::names_match(a, b))
    })
}

/// The folder to offer for a read of `target`: the folder holding it (a
/// folder itself for a folder target), symlinks resolved. An error says
/// why it is never offered: the filesystem root, the home folder or the
/// folder of homes, GovRun's own folders (`protected`), key and
/// credential stores, browser profiles, or a file the safety floor treats
/// as a secret.
pub fn offer(target: &Path, home: Option<&Path>, protected: &[PathBuf]) -> Result<PathBuf, String> {
    let real = target
        .canonicalize()
        .map_err(|_| "it does not exist".to_string())?;
    if real.is_file() && govrun_govern::floor::is_credential_file(&real.to_string_lossy()) {
        return Err("it is a secret file (keys, .env, credentials)".into());
    }
    let folder = if real.is_dir() {
        real.clone()
    } else {
        real.parent().map(Path::to_path_buf).unwrap_or(real.clone())
    };
    let home = home.and_then(|h| h.canonicalize().ok());
    if folder.parent().is_none() {
        return Err("it is the filesystem root".into());
    }
    if home.as_deref() == Some(folder.as_path()) {
        return Err("it is your home folder; name a folder inside it".into());
    }
    let homes = ["/Users", "/home", "C:\\Users"];
    if homes
        .iter()
        .any(|h| Path::new(h).canonicalize().ok().as_deref() == Some(folder.as_path()))
    {
        return Err("it is the folder of home folders".into());
    }
    for p in protected {
        let p = p.canonicalize().unwrap_or_else(|_| p.clone());
        if folder.starts_with(&p) || p.starts_with(&folder) {
            return Err("it holds the harness's own records (audit, sessions, config)".into());
        }
    }
    if let Some(run) = NEVER_PARTS.iter().find(|r| contains_run(&real, r)) {
        return Err(format!(
            "{} holds keys, credentials or a browser profile",
            run.join("/")
        ));
    }
    // A folder that holds a never-offered one (`~/Library` holds the
    // keychains) is too broad: refused, never widened.
    if let Some(h) = &home {
        for run in NEVER_PARTS {
            let never: PathBuf = run.iter().fold(h.clone(), |p, part| p.join(part));
            if never.starts_with(&folder) {
                return Err(format!(
                    "it holds {}; name a narrower folder",
                    never.display()
                ));
            }
        }
    }
    Ok(folder)
}

/// The folder to offer for a write outside the workspace at `target`:
/// the target itself when it is a folder the call makes or moves to
/// (`folder`), else the folder that holds it. It need not exist yet: the
/// part that exists is resolved, links followed, and the rest kept. An
/// error says why it is never offered: what [`offer`] never offers, plus
/// a drive root.
pub fn offer_write(
    target: &Path,
    folder: bool,
    home: Option<&Path>,
    protected: &[PathBuf],
) -> Result<PathBuf, String> {
    let want = if folder || target.is_dir() {
        target.to_path_buf()
    } else {
        target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| target.to_path_buf())
    };
    // The nearest part that exists, resolved, then what is still to come.
    let mut base = want.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let real = loop {
        if let Ok(r) = base.canonicalize() {
            break r;
        }
        match (base.file_name().map(|n| n.to_os_string()), base.parent()) {
            (Some(n), Some(p)) => {
                rest.push(n);
                base = p.to_path_buf();
            }
            _ => return Err("it cannot be placed".into()),
        }
    };
    let made = rest.iter().rev().fold(real.clone(), |p, n| p.join(n));
    if made.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("it cannot be placed".into());
    }
    if rest.is_empty() {
        // An existing folder: every check a read offer makes.
        return offer(&made, home, protected);
    }
    // A folder still to be made: offered when the folder it goes in
    // could be, or is the home folder itself (`mkdir ~/new-app`).
    let home_real = home.and_then(|h| h.canonicalize().ok());
    if home_real.as_deref() != Some(real.as_path()) {
        if real.parent().is_none() {
            return Err("it is the filesystem root".into());
        }
        offer(&real, home, protected)?;
    }
    if let Some(run) = NEVER_PARTS.iter().find(|r| contains_run(&made, r)) {
        return Err(format!(
            "{} holds keys, credentials or a browser profile",
            run.join("/")
        ));
    }
    Ok(made)
}

/// Why `folder` is too wide to open: it is, or holds, one of `keep` (the
/// workspace, a readable folder). `None` when it is narrower.
pub fn too_wide(folder: &Path, keep: &[PathBuf]) -> Option<String> {
    keep.iter()
        .find(|k| k.starts_with(folder))
        .map(|k| format!("it holds {}; name a narrower folder", k.display()))
}

/// The harness's own folders, never offered: the gate's (data, config,
/// audit), `GOVRUN_AUDIT_DIR`, and the session sockets' folder.
pub fn protected_folders(gate_homes: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = gate_homes.to_vec();
    out.extend(
        [
            govrun_core::paths::data_dir(),
            govrun_core::paths::config_dir(),
            std::env::var_os("GOVRUN_AUDIT_DIR").map(PathBuf::from),
            govrun_engines::screens::socket_dir(),
        ]
        .into_iter()
        .flatten(),
    );
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_plain_outside_file_offers_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("notes.txt");
        std::fs::write(&f, "x").unwrap();
        let got = offer(&f, None, &[]).unwrap();
        assert_eq!(got, dir.path().canonicalize().unwrap());
        assert_eq!(offer(dir.path(), None, &[]).unwrap(), got);
    }

    #[test]
    fn the_never_offered_list_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "x").unwrap();
        std::fs::write(home.join(".env"), "x").unwrap();
        std::fs::write(home.join("plain"), "x").unwrap();
        assert!(offer(&ssh.join("config"), Some(&home), &[]).is_err());
        assert!(offer(&home.join(".env"), Some(&home), &[]).is_err());
        // A file right in the home folder would offer the home: refused.
        assert!(
            offer(&home.join("plain"), Some(&home), &[])
                .unwrap_err()
                .contains("home folder")
        );
        assert!(offer(Path::new("/"), None, &[]).is_err());
        let gov = dir.path().join("govrun-data");
        std::fs::create_dir_all(&gov).unwrap();
        std::fs::write(gov.join("a.jsonl"), "x").unwrap();
        assert!(offer(&gov.join("a.jsonl"), None, std::slice::from_ref(&gov)).is_err());
        // A symlink into .ssh is judged where it points.
        let link = dir.path().join("innocent");
        std::os::unix::fs::symlink(&ssh, &link).unwrap();
        assert!(offer(&link.join("config"), None, &[]).is_err());
        assert!(offer(&dir.path().join("missing"), None, &[]).is_err());
        // A folder holding a never-offered one is too broad.
        let lib = home.join("Library");
        std::fs::create_dir_all(lib.join("Keychains")).unwrap();
        std::fs::write(lib.join("notes.txt"), "x").unwrap();
        assert!(
            offer(&lib.join("notes.txt"), Some(&home), &[])
                .unwrap_err()
                .contains("narrower")
        );
    }

    #[test]
    fn a_write_offers_the_narrowest_folder_never_home_or_root() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("code")).unwrap();
        let real_home = home.canonicalize().unwrap();
        // A folder to be made in the home folder: that folder itself.
        assert_eq!(
            offer_write(&home.join("new-app"), true, Some(&home), &[]).unwrap(),
            real_home.join("new-app")
        );
        // A file: the folder that holds it, made or not.
        assert_eq!(
            offer_write(&home.join("code/app/index.js"), false, Some(&home), &[]).unwrap(),
            real_home.join("code/app")
        );
        // Never the home folder, the filesystem root or a key folder.
        assert!(offer_write(&home.join("notes.txt"), false, Some(&home), &[]).is_err());
        assert!(offer_write(&home, true, Some(&home), &[]).is_err());
        assert!(offer_write(Path::new("/"), true, Some(&home), &[]).is_err());
        assert!(offer_write(Path::new("/new-top"), true, Some(&home), &[]).is_err());
        assert!(offer_write(&home.join(".ssh/x"), true, Some(&home), &[]).is_err());
        let gov = dir.path().join("govrun-data");
        std::fs::create_dir_all(&gov).unwrap();
        assert!(offer_write(&gov.join("x"), true, None, std::slice::from_ref(&gov)).is_err());
    }

    #[test]
    fn a_folder_holding_the_workspace_or_a_readable_folder_is_too_wide() {
        // The review's input: a note beside the workspace offered ~/code,
        // which holds the workspace and its siblings.
        let keep = vec![PathBuf::from("/srv/code/proj")];
        assert!(too_wide(Path::new("/srv/code"), &keep).is_some());
        assert!(too_wide(Path::new("/srv/code/proj"), &keep).is_some());
        assert!(too_wide(Path::new("/srv/code/other"), &keep).is_none());
    }
}
