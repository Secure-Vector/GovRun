//! Platform behaviour that can be checked on any OS: path folding for
//! Windows, the Windows environment kept for children, bash lookup, CRLF
//! sources. The Windows-only runtime checks are in `bash_windows.rs`.

use std::path::{Path, PathBuf};

use govrun_tools::fence::path_within;
use govrun_tools::tools::bash::{NO_BASH, WINDOWS_BASE_ENV, find_program};

#[test]
fn fence_case_insensitive_on_windows() {
    let root = PathBuf::from(r"C:\Work\Repo");
    // The verbatim form canonicalize returns, another case, either slash.
    let p = PathBuf::from(r"\\?\c:\work\REPO\src\Main.rs");
    assert_eq!(
        path_within(&p, &root, true),
        Some(["src", "Main.rs"].iter().collect::<PathBuf>())
    );
    assert_eq!(path_within(&p, &root, false), None, "case kept on Unix");
    assert_eq!(
        path_within(Path::new(r"C:/Work/Repo"), &root, true),
        Some(PathBuf::new())
    );
    // A sibling that shares a prefix is outside.
    assert_eq!(
        path_within(Path::new(r"C:\Work\Repository\x"), &root, true),
        None
    );
    // UNC shares.
    assert!(
        path_within(
            Path::new(r"\\?\UNC\server\share\repo\a"),
            Path::new(r"\\server\share\repo"),
            true
        )
        .is_some()
    );
    // Unix paths as before.
    assert_eq!(
        path_within(Path::new("/w/a/b"), Path::new("/w"), false),
        Some(PathBuf::from("a/b"))
    );
    assert_eq!(
        path_within(Path::new("/wx/a"), Path::new("/w"), false),
        None
    );
}

#[test]
fn scrub_keeps_windows_essentials() {
    for name in [
        "SYSTEMROOT",
        "PATH",
        "PATHEXT",
        "TEMP",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "COMSPEC",
    ] {
        assert!(
            WINDOWS_BASE_ENV
                .iter()
                .any(|k| k.eq_ignore_ascii_case(name)),
            "{name} is dropped"
        );
    }
}

#[test]
fn bash_is_found_on_path_with_its_extension() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::write(b.path().join("bash.exe"), "").unwrap();
    let path = std::env::join_paths([a.path(), b.path()]).unwrap();
    assert_eq!(
        find_program("bash", &path, &[".com", ".exe"]),
        Some(b.path().join("bash.exe"))
    );
    assert_eq!(find_program("bash", &path, &[""]), None);
    assert_eq!(NO_BASH, "bash not found · install Git for Windows");
}

#[test]
fn crlf_source_outline() {
    let src = "fn one() {\r\n    1\r\n}\r\n\r\nfn two() {\r\n    2\r\n}\r\n";
    let outline = govrun_tools::outline::outline("rs", src);
    assert!(!outline.contains('\r'), "{outline:?}");
    assert!(
        outline.contains("one") && outline.contains("two"),
        "{outline}"
    );
    assert!(outline.contains("total 7 lines"), "{outline}");
    let toon = govrun_tools::outline::toon("rs", src);
    assert!(!toon.contains('\r'));
}

#[test]
fn folding_never_shifts_the_tail() {
    let root = PathBuf::from(r"C:\Work\Repo");
    let kelvin = '\u{212A}';
    // The Kelvin sign lowercases to a one-byte `k`: the tail must still
    // start at the right component.
    let p = PathBuf::from(format!(r"C:\Work\Repo\.govrun\{kelvin}x"));
    let tail = path_within(&p, &root, true).unwrap();
    assert_eq!(tail.iter().next().unwrap(), ".govrun");
    let four: String = std::iter::repeat_n(kelvin, 4).collect();
    let p = PathBuf::from(format!(r"C:\Work\{four}\.govrun\brief.md"));
    let root4 = PathBuf::from(format!(r"C:\Work\{four}"));
    let tail = path_within(&p, &root4, true).unwrap();
    assert_eq!(tail.iter().next().unwrap(), ".govrun");
    // A root spelled with Kelvin signs is not a root spelled with k.
    assert_eq!(
        path_within(Path::new(r"C:\Work\kkkk\.govrun"), &root4, true),
        None
    );
    // The dotted capital I (two bytes lowercase to three) never panics.
    let dotted = PathBuf::from("C:\\\u{130}stanbul\\.govrun\\x");
    let tail = path_within(&dotted, Path::new("C:\\\u{130}stanbul"), true).unwrap();
    assert_eq!(tail.iter().next().unwrap(), ".govrun");
    assert_eq!(
        path_within(
            Path::new("C:\\istanbul\\.govrun"),
            Path::new("C:\\\u{130}stanbul"),
            true
        ),
        None
    );
}

#[test]
fn only_absolute_path_entries_are_searched() {
    // A relative PATH entry that names, from the folder the tests run in,
    // a folder holding `bash.exe` (the cwd itself is never changed: it is
    // shared by every test in this binary). Under cargo's target tmp dir,
    // so it is on the same drive as the cwd on Windows too.
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    std::fs::write(dir.path().join("bash.exe"), "").unwrap();
    let here = std::env::current_dir().unwrap();
    let there = dir.path();
    let common = here
        .components()
        .zip(there.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = std::path::PathBuf::new();
    for _ in here.components().skip(common) {
        rel.push("..");
    }
    for c in there.components().skip(common) {
        rel.push(c);
    }
    assert!(rel.is_relative(), "{rel:?}");
    assert!(
        rel.join("bash.exe").is_file(),
        "the entry names it: {rel:?}"
    );
    let found = find_program("bash", rel.as_os_str(), &[".exe"]);
    assert_eq!(found, None, "a relative PATH entry never wins");
}

#[test]
fn git_bash_wins_and_the_wsl_launcher_is_refused() {
    use govrun_tools::tools::bash::{choose_bash, git_bash_paths};
    let root = tempfile::tempdir().unwrap();
    let sys = root.path().join("Windows");
    let wsl = sys.join("System32").join("bash.exe");
    let git = root.path().join("Program Files").join("Git");
    let store = root.path().join("WindowsApps").join("bash.exe");
    for f in [&wsl, &store, &git_bash_paths(&git)[0]] {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, "").unwrap();
    }
    // The WSL launcher and the store alias come first on PATH; Git's bash
    // is still the one chosen, and without it none is.
    let order = vec![wsl.clone(), store.clone(), git_bash_paths(&git)[0].clone()];
    assert_eq!(
        choose_bash(&order, Some(&sys)),
        Some(git_bash_paths(&git)[0].clone())
    );
    // With `SystemRoot` unknown, the launcher is still refused by its folder.
    assert_eq!(choose_bash(&[wsl.clone(), store.clone()], None), None);
    assert_eq!(choose_bash(&[wsl, store], Some(&sys)), None);
}

#[test]
fn the_command_is_always_one_quoted_argument() {
    use govrun_tools::tools::bash::quote_windows_arg;
    assert_eq!(quote_windows_arg("ls *.rs"), r#""ls *.rs""#);
    assert_eq!(quote_windows_arg("@file"), r#""@file""#);
    assert_eq!(quote_windows_arg(r#"echo "hi""#), r#""echo \"hi\"""#);
    assert_eq!(quote_windows_arg(r"a\b\"), r#""a\b\\""#);
    assert_eq!(quote_windows_arg(r#"x\"y"#), r#""x\\\"y""#);
}
