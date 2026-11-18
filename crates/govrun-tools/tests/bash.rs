#![cfg(unix)]

mod common;

use std::time::{Duration, Instant};

use common::{call, setup, toolbox_with};
use govrun_context::{SpillHandle, SpillStore};
use govrun_tools::{Limits, ShapeClass};
use serde_json::json;

#[tokio::test]
async fn echo_and_exit_code() {
    let (_dir, tb) = setup();
    let out = tb
        .run(&call("bash", json!({"command": "echo hello"})))
        .await
        .unwrap();
    assert!(out.text.starts_with("hello\n"));
    assert!(
        out.text
            .lines()
            .last()
            .unwrap()
            .starts_with("exit: 0, duration: ")
    );
    assert_eq!(out.shape.as_ref().unwrap().classes, vec![ShapeClass::Read]);
    let out = tb
        .run(&call("bash", json!({"command": "echo oops >&2; exit 3"})))
        .await
        .unwrap();
    assert!(out.text.contains("oops"));
    assert!(
        out.text
            .lines()
            .last()
            .unwrap()
            .starts_with("exit: 3, duration: ")
    );
    assert!(out.summary.contains("1 stderr lines"));
}

#[tokio::test]
async fn runs_in_the_workspace_and_fenced_cwd() {
    let (dir, tb) = setup();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let out = tb
        .run(&call("bash", json!({"command": "pwd", "cwd": "sub"})))
        .await
        .unwrap();
    let pwd = std::fs::canonicalize(out.text.lines().next().unwrap()).unwrap();
    assert_eq!(pwd, std::fs::canonicalize(dir.path().join("sub")).unwrap());
    // A folder outside the fence is a move there, as `cd ..` would be (the
    // floor judges it); the intent names that folder, for path rules and
    // the audit.
    let outside = call("bash", json!({"command": "pwd", "cwd": ".."}));
    assert_eq!(
        tb.intent(&outside).unwrap().paths,
        vec![std::fs::canonicalize(dir.path()).unwrap().join("..")]
    );
    let out = tb.run(&outside).await.unwrap();
    let pwd = std::fs::canonicalize(out.text.lines().next().unwrap()).unwrap();
    assert_eq!(pwd, std::fs::canonicalize(dir.path().join("..")).unwrap());
    // A folder that cannot be reached stops the shell before the command.
    let gone = call(
        "bash",
        json!({"command": "echo ran", "cwd": "/nonexistent-govrun-cwd/x"}),
    );
    let out = tb.run(&gone).await.unwrap();
    assert!(!out.text.contains("ran"), "{}", out.text);
}

#[tokio::test]
async fn a_cd_lasts_for_the_session_inside_the_workspace_only() {
    let (dir, tb) = setup();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let sub = std::fs::canonicalize(dir.path().join("sub")).unwrap();
    tb.run(&call("bash", json!({"command": "cd sub"})))
        .await
        .unwrap();
    // The next call starts there, and its intent (what the gate and the
    // floor see) names that folder.
    let next = call("bash", json!({"command": "pwd"}));
    assert_eq!(tb.intent(&next).unwrap().paths, vec![sub.clone()]);
    let out = tb.run(&next).await.unwrap();
    assert_eq!(
        std::fs::canonicalize(out.text.lines().next().unwrap()).unwrap(),
        sub
    );
    // `cd /` does not move the session.
    let out = tb
        .run(&call("bash", json!({"command": "cd /"})))
        .await
        .unwrap();
    assert!(out.text.contains("the shell stays in"), "{}", out.text);
    assert!(
        out.text.contains("/ is outside the workspace"),
        "{}",
        out.text
    );
    assert_eq!(tb.fence().shell_cwd(), sub);
    // A `cd` into the temp folder is no move outside: nothing to say.
    let out = tb
        .run(&call("bash", json!({"command": "cd /tmp"})))
        .await
        .unwrap();
    assert!(!out.text.contains("the shell stays in"), "{}", out.text);
    // A failed call does not move it either.
    tb.run(&call("bash", json!({"command": "cd ..; exit 1"})))
        .await
        .unwrap();
    assert_eq!(tb.fence().shell_cwd(), sub);
    // A deleted folder falls back to the workspace.
    std::fs::remove_dir(&sub).unwrap();
    let ws = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(tb.fence().shell_cwd(), ws);
    let out = tb
        .run(&call("bash", json!({"command": "pwd"})))
        .await
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(out.text.lines().next().unwrap()).unwrap(),
        ws
    );
}

#[tokio::test]
async fn a_tool_child_carries_the_session_marker() {
    let (_dir, tb) = setup();
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "echo \"m=$GOVRUN_IN_SESSION\""}),
        ))
        .await
        .unwrap();
    assert!(out.text.starts_with("m=1"), "{}", out.text);
}

#[tokio::test]
async fn a_call_answered_on_its_harness_config_ask_carries_the_asked_marker_once() {
    let (_dir, tb) = setup();
    let c = call("bash", json!({"command": "echo \"m=$GOVRUN_IN_SESSION\""}));
    tb.mark_asked_config(&c.id);
    let out = tb.run(&c).await.unwrap();
    assert!(out.text.starts_with("m=asked"), "{}", out.text);
    // Taken once: the next run is an ordinary session call.
    let out = tb.run(&c).await.unwrap();
    assert!(out.text.starts_with("m=1"), "{}", out.text);
}

#[tokio::test]
async fn timeout_kills_the_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        // Time for a loaded host to start the shell and write the pid.
        bash_timeout: Duration::from_secs(3),
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    let started = Instant::now();
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "sleep 120 & echo $! > child.pid; sleep 120"}),
        ))
        .await
        .unwrap();
    // Cut at the timeout, far short of the 120 s the command would take.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(20), "took {took:?}");
    assert!(
        out.text
            .lines()
            .last()
            .unwrap()
            .starts_with("exit: timeout, duration: ")
    );
    assert!(out.text.ends_with("timed_out: true"));
    assert!(out.summary.contains("timed_out"));
    let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The background child is gone (allow a moment for reaping: a zombie
    // still answers signal 0, and a container's init can take seconds).
    let mut alive = true;
    for _ in 0..100 {
        // SAFETY: signal 0 only checks that the process exists.
        alive = unsafe { libc::kill(pid, 0) } == 0;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "background child {pid} survived the timeout");
}

#[tokio::test]
async fn timeout_keeps_partial_output() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        bash_timeout: Duration::from_secs(1),
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "sh -c 'echo before; sleep 30'"}),
        ))
        .await
        .unwrap();
    assert!(out.text.starts_with("before\n"), "{}", out.text);
    assert!(out.text.ends_with("timed_out: true"));
}

#[tokio::test]
async fn huge_line_without_newline_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        bash_output_cap: 1000,
        ..Limits::default()
    };
    let (tb, spill) = toolbox_with(dir.path(), limits);
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "head -c 1048576 /dev/zero | tr '\\0' 'a'"}),
        ))
        .await
        .unwrap();
    assert!(out.text.len() < 1300, "{}", out.text.len());
    assert!(out.text.contains("bytes not shown"));
    // Memory stays bounded: 64 x cap kept in full, then only the tail.
    let marker = out.text.lines().find(|l| l.contains("spill/")).unwrap();
    let trailer = govrun_tools::toon::decode_inline(out.text.lines().last().unwrap()).unwrap();
    let spilled = trailer.iter().find(|(k, _)| k == "spilled").unwrap();
    assert!(marker.contains(spilled.1.as_str().unwrap()), "{marker}");
    let key = marker
        .split(".govrun/spill/")
        .nth(1)
        .unwrap()
        .trim_end_matches(".txt]");
    let kept = spill
        .get(
            &SpillHandle {
                key: key.to_string(),
                bytes: 0,
            },
            None,
        )
        .unwrap();
    assert!(kept.len() < 70_000, "{}", kept.len());
    assert!(kept.contains("bytes not kept"));
}

#[tokio::test]
async fn environment_is_scrubbed() {
    // SAFETY: set before any child is spawned by this test; the names are
    // unique to this test binary.
    unsafe {
        std::env::set_var("MY_SECRET_KEY", "fake-value-123");
        std::env::set_var("GOVRUN_TEST_ALLOWED", "visible");
        std::env::set_var("GOVRUN_TEST_TOKEN", "fake-token-456");
        std::env::set_var("AWS_ACCESS_KEY_ID", "AKIAFAKEFAKEFAKEFAKE");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "fake/secret/access/key/value");
        std::env::set_var("AWS_SESSION_TOKEN", "fake-session-token-789");
        std::env::set_var("AWS_PROFILE", "govrun-test-profile");
    }
    let dir = tempfile::tempdir().unwrap();
    let (tb, _) = toolbox_with(dir.path(), Limits::default());
    let tb = tb.with_env_allow(vec![
        "GOVRUN_TEST_ALLOWED".into(),
        "GOVRUN_TEST_TOKEN".into(),
        "MY_SECRET_KEY".into(),
        "AWS_ACCESS_KEY_ID".into(),
        "AWS_SECRET_ACCESS_KEY".into(),
        "AWS_SESSION_TOKEN".into(),
        "AWS_PROFILE".into(),
    ]);
    let out = tb
        .run(&call("bash", json!({"command": "env"})))
        .await
        .unwrap();
    assert!(!out.text.contains("MY_SECRET_KEY"));
    assert!(!out.text.contains("fake-value-123"));
    assert!(!out.text.contains("fake-token-456"));
    assert!(out.text.contains("GOVRUN_TEST_ALLOWED=visible"));
    assert!(out.text.contains("PATH="));
    // AWS credentials never reach the child, even when allowlisted; the
    // profile name does, so the user's own `aws` commands keep working.
    for name in [
        "AWS_ACCESS_KEY_ID=",
        "AWS_SECRET_ACCESS_KEY=",
        "AWS_SESSION_TOKEN=",
    ] {
        assert!(!out.text.contains(name), "{name} reached the child");
    }
    assert!(!out.text.contains("fake-session-token-789"));
    assert!(out.text.contains("AWS_PROFILE=govrun-test-profile"));
}

#[tokio::test]
async fn large_output_spills_the_middle() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        bash_output_cap: 1000,
        ..Limits::default()
    };
    let (tb, spill) = toolbox_with(dir.path(), limits);
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "i=0; while [ $i -lt 2000 ]; do echo line$i; i=$((i+1)); done"}),
        ))
        .await
        .unwrap();
    assert!(out.text.starts_with("line0\n"));
    assert!(out.text.contains("line1999\n"));
    let marker = out
        .text
        .lines()
        .find(|l| l.starts_with("[… ") && l.contains("spill/"))
        .expect("spill marker");
    let key = marker
        .split(".govrun/spill/")
        .nth(1)
        .unwrap()
        .trim_end_matches(".txt]");
    let bytes: u64 = marker
        .split('(')
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let full = spill
        .get(
            &SpillHandle {
                key: key.to_string(),
                bytes,
            },
            None,
        )
        .expect("spilled content");
    assert_eq!(full.len() as u64, bytes);
    assert!(full.starts_with("line0\n"));
    assert!(full.contains("line1000\n"));
    assert!(full.contains("line1999\n"));
    assert!(!out.text.contains("line1000\n"));
    assert!(out.text.len() < 1300);
}

#[tokio::test]
async fn secrets_are_redacted_from_output() {
    let (_dir, tb) = setup();
    let out = tb
        .run(&call(
            "bash",
            json!({"command": "echo AKIAABCDEFGHIJKLMNOP"}),
        ))
        .await
        .unwrap();
    assert!(out.text.contains("[redacted:aws]"));
    assert_eq!(out.redactions, 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_dropped_run_kills_the_whole_process_group() {
    let (dir, tb) = setup();
    let c = call(
        "bash",
        json!({"command": "echo $$ > pgid.txt; sleep 30 & wait"}),
    );
    // Dropping the future is how the loop cancels a running command: once
    // the shell has written its group id (up to 10 s on a loaded host).
    let pid_file = dir.path().join("pgid.txt");
    let written = || {
        std::fs::read_to_string(&pid_file)
            .ok()
            .filter(|t| t.ends_with('\n'))
    };
    {
        let run = tb.run(&c);
        tokio::pin!(run);
        let wait = tokio::time::timeout(Duration::from_secs(10), async {
            while written().is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let running = tokio::select! {
            _ = &mut run => false,
            w = wait => w.is_ok(),
        };
        assert!(running, "the command should still have been running");
    }
    let pgid: i32 = written().expect("the group id").trim().parse().unwrap();
    // Killed at once; reaped by init within a moment (seconds in a
    // container), and a zombie still answers signal 0.
    let mut alive = true;
    for _ in 0..100 {
        // SAFETY: signal 0 only checks whether any process of the group exists.
        alive = unsafe { libc::kill(-pgid, 0) == 0 };
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "a process of group {pgid} survived the cancel");
}

#[tokio::test]
async fn a_huge_timeout_does_not_overflow_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        bash_timeout: Duration::from_secs(u64::MAX),
        ..Limits::default()
    };
    let (tb, _spill) = toolbox_with(dir.path(), limits);
    let out = tb
        .run(&call("bash", json!({"command": "echo ok"})))
        .await
        .unwrap();
    assert!(out.text.starts_with("ok\n"), "{}", out.text);
}

/// A key pasted on the "key needed" card lives in the session store, never
/// in the process environment: a `!command` (the bash tool) never sees it,
/// even with its name allowlisted, and its text is redacted from output.
#[tokio::test]
async fn a_pasted_key_never_reaches_the_bash_child_env() {
    const SENTINEL: &str = "sk-test-SENTINEL-93";
    assert!(govrun_core::session_keys::set(
        "GOVRUN_T93_BASH_KEY",
        &govrun_core::session_keys::SecretText::new(SENTINEL.to_string())
    ));
    let dir = tempfile::tempdir().unwrap();
    let (tb, _) = toolbox_with(dir.path(), Limits::default());
    let tb = tb.with_env_allow(vec!["GOVRUN_T93_BASH_KEY".into()]);
    let out = tb
        .run(&call("bash", json!({"command": "env"})))
        .await
        .unwrap();
    assert!(out.text.contains("PATH="), "{}", out.text);
    assert!(!out.text.contains("GOVRUN_T93_BASH_KEY"), "{}", out.text);
    assert!(!out.text.contains(SENTINEL), "{}", out.text);
    // Printed by a command, it is redacted like an environment key.
    let out = tb
        .run(&call(
            "bash",
            json!({"command": format!("echo {SENTINEL}")}),
        ))
        .await
        .unwrap();
    assert!(!out.text.contains(SENTINEL), "{}", out.text);
    assert!(out.text.contains("[redacted:session-key]"), "{}", out.text);
}

#[tokio::test]
async fn a_plain_delete_of_the_sessions_own_temp_file_is_no_delete() {
    use govrun_tools::ShapeClass::{Delete, ForceDelete};
    let (_dir, tb) = setup();
    let t = tempfile::tempdir().unwrap();
    let own = t.path().join("pw-launch-test.mjs");
    let other = t.path().join("not-ours.txt");
    std::fs::write(&other, "x").unwrap();
    let classes = |c: &str| {
        tb.intent(&call("bash", json!({ "command": c })))
            .unwrap()
            .shape
            .unwrap()
            .classes
    };
    // A write into the temp folder is not a write outside the workspace.
    let write = format!("echo x > {}", own.display());
    assert!(!classes(&write).contains(&govrun_tools::ShapeClass::WriteOutsideWorkspace));
    let rm_own = format!("rm -f {}", own.display());
    // A call that failed leaves nothing the session's own.
    let failed = format!("echo x > {}; exit 1", own.display());
    tb.run(&call("bash", json!({ "command": failed })))
        .await
        .unwrap();
    // Before the session wrote it, a plain delete.
    assert_eq!(classes(&rm_own), vec![Delete]);
    tb.run(&call("bash", json!({ "command": write })))
        .await
        .unwrap();
    assert!(
        !classes(&rm_own).contains(&Delete),
        "{:?}",
        classes(&rm_own)
    );
    // A file it did not write stays a plain delete; a recursive one forced.
    let rm_other = format!("rm -f {} {}", own.display(), other.display());
    assert_eq!(classes(&rm_other), vec![Delete]);
    let rm_r = format!("rm -rf {}", own.display());
    assert!(classes(&rm_r).contains(&ForceDelete));
}
