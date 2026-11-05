use std::io::Write;
use std::process::{Command, Stdio};

fn run(args: &[&str], input: &str) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rs_cli"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
    )
}

#[test]
fn prints_every_line_by_default() {
    assert_eq!(run(&[], "a\nb\nc\n"), (0, "a\nb\nc\n".to_string()));
}

#[test]
fn limit_keeps_the_first_lines() {
    assert_eq!(run(&["--limit", "2"], "a\nb\nc\n"), (0, "a\nb\n".to_string()));
}

#[test]
fn number_prefixes_each_line_from_one() {
    assert_eq!(
        run(&["--number"], "a\nb\n"),
        (0, "1: a\n2: b\n".to_string())
    );
}

#[test]
fn number_counts_only_the_lines_kept_by_limit() {
    assert_eq!(
        run(&["--number", "--limit", "2"], "a\nb\nc\n"),
        (0, "1: a\n2: b\n".to_string())
    );
}

#[test]
fn unknown_flags_still_fail() {
    assert_eq!(run(&["--nope"], "a\n").0, 2);
}
