//! `govrun help` and `govrun /help` print the first screen: the
//! same text as `/help` in the harness, no colour, exit 0.

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_govrun"))
        .args(args)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("APPDATA", home.path())
        .env("LOCALAPPDATA", home.path())
        .env("GOVRUN_APP_URL", "http://127.0.0.1:9")
        .env_remove("GOVRUN_LAUNCHER")
        .output()
        .expect("run govrun")
}

#[test]
fn help_and_slash_help_print_the_first_screen_without_colour() {
    for arg in ["help", "/help"] {
        let out = run(&[arg]);
        assert_eq!(out.status.code(), Some(0), "{arg}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains('\u{1b}'), "{arg}: {text}");
        assert!(text.starts_with('G'), "{arg}: {text}");
        for w in ["/cost", "/launcher", "/remote", "/help all", "★ built into"] {
            assert!(text.contains(w), "{arg} {w}: {text}");
        }
    }
    assert_eq!(run(&["help"]).stdout, run(&["/help"]).stdout);
}
