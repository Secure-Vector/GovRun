mod common;

use govrun_tools::{Fence, FenceError};

#[test]
fn relative_paths_join_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    common::write(dir.path(), "src/a.rs", "x");
    let f = Fence::new(dir.path()).unwrap();
    let p = f.resolve("src/a.rs").unwrap();
    assert_eq!(p, f.workspace().join("src/a.rs"));
    // Missing files still resolve (write targets), `.` segments vanish.
    let q = f.resolve("./src/new/b.rs").unwrap();
    assert_eq!(q, f.workspace().join("src/new/b.rs"));
    // `~` is a plain folder name, never the home directory.
    let h = f.resolve("~/x").unwrap();
    assert!(h.starts_with(f.workspace()));
}

#[test]
fn dotdot_escape_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("ws")).unwrap();
    let f = Fence::new(dir.path().join("ws")).unwrap();
    assert!(matches!(f.resolve("../x"), Err(FenceError::Outside(_))));
    assert!(matches!(
        f.resolve("a/../../x"),
        Err(FenceError::Outside(_))
    ));
    #[cfg(unix)]
    assert!(matches!(
        f.resolve("/etc/passwd"),
        Err(FenceError::Outside(_))
    ));
    let abs_outside = dir.path().join("other.txt");
    assert!(matches!(
        f.resolve(abs_outside.to_str().unwrap()),
        Err(FenceError::Outside(_))
    ));
    assert!(f.resolve("a/../b").is_ok());
    assert!(matches!(f.resolve(""), Err(FenceError::Empty)));
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "s").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("link")).unwrap();
    std::os::unix::fs::symlink(outside.join("nope.txt"), ws.join("dangling")).unwrap();
    let f = Fence::new(&ws).unwrap();
    assert!(matches!(
        f.resolve("link/secret.txt"),
        Err(FenceError::Outside(_))
    ));
    assert!(f.resolve_write("link/new.txt").is_err());
    assert!(matches!(
        f.resolve_write("dangling"),
        Err(FenceError::DanglingLink(_))
    ));
}

#[test]
fn extra_root_is_readable_not_writable() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let extra = dir.path().join("extra");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&extra).unwrap();
    let f = Fence::new(&ws)
        .unwrap()
        .with_extra_roots(std::slice::from_ref(&extra));
    let target = extra.join("notes.md");
    assert!(f.resolve(target.to_str().unwrap()).is_ok());
    assert!(f.resolve_write(target.to_str().unwrap()).is_err());
}

#[test]
fn git_is_read_only_and_spill_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    common::write(dir.path(), ".git/config", "[core]");
    common::write(dir.path(), ".govrun/spill/0123456789abcdef.txt", "out");
    let f = Fence::new(dir.path()).unwrap();
    assert!(f.resolve(".git/config").is_ok());
    assert!(matches!(
        f.resolve_write(".git/config"),
        Err(FenceError::GitReadOnly(_))
    ));
    assert!(matches!(
        f.resolve_write(".git/hooks/pre-commit"),
        Err(FenceError::GitReadOnly(_))
    ));
    assert!(f.resolve_write(".gitignore").is_ok());
    assert!(matches!(
        f.resolve_write("vendor/lib/.git/hooks/post-merge"),
        Err(FenceError::GitReadOnly(_))
    ));
    assert!(f.resolve_write("vendor/lib/.github/ci.yml").is_ok());
    assert!(f.resolve(".govrun/spill/0123456789abcdef.txt").is_ok());
}

/// Unicode spellings of `.git` and `.govrun` (fold, Kelvin sign, long s,
/// fullwidth, decomposed, zero-width): each is refused, or the write it
/// allows lands somewhere other than the protected folders.
#[test]
fn unicode_spellings_never_reach_git_or_govrun() {
    let dir = tempfile::tempdir().unwrap();
    common::write(dir.path(), ".git/config", "[core]");
    common::write(dir.path(), ".git/hooks/pre-commit", "orig");
    common::write(dir.path(), ".govrun/brief.md", "brief");
    let f = Fence::new(dir.path()).unwrap();
    for p in [
        ".git/hoo\u{212a}s/pre-commit",
        ".git/HOOKS/pre-commit",
        ".GIT/config",
        ".G\u{130}T/config",
        ".g\u{131}t/config",
        "\u{ff0e}git/config",
        ".\u{ff47}it/hooks/pre-commit",
        ".gi\u{307}t/config",
        ".g\u{200d}it/config",
        ".GOVRUN/brief.md",
        "\u{ff0e}govrun/brief.md",
        ".\u{ff47}ovrun/brief.md",
        ".go\u{30c}vrun/brief.md",
        ".gov\u{200b}run/brief.md",
    ] {
        if let Ok(full) = f.resolve_write(p) {
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, "x").unwrap();
        }
    }
    let read = |rel: &str| std::fs::read_to_string(dir.path().join(rel)).unwrap();
    assert_eq!(read(".git/config"), "[core]");
    assert_eq!(read(".git/hooks/pre-commit"), "orig");
    assert_eq!(read(".govrun/brief.md"), "brief");
}
