//! `job` starts a command that outlives the call, streams its
//! output to a ring and a spill file, reads it in pieces, stops its whole
//! group, and ends with the session.
#![cfg(unix)]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{call, setup, toolbox_with};
use govrun_tools::{Limits, ToolError, Toolbox};
use serde_json::{Value, json};

async fn job(tb: &Toolbox, input: Value) -> Result<String, ToolError> {
    tb.run(&call("job", input)).await.map(|o| o.text)
}

async fn start(tb: &Toolbox, command: &str) -> String {
    job(tb, json!({ "action": "start", "command": command }))
        .await
        .unwrap()
}

async fn read(tb: &Toolbox, id: &str, wait_ms: u64) -> String {
    job(
        tb,
        json!({ "action": "read", "id": id, "wait_ms": wait_ms }),
    )
    .await
    .unwrap()
}

/// True while a process with this pid exists.
fn pid_alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The pid a job wrote to `file` in the workspace, once it is there.
async fn pid_in(dir: &Path, file: &str) -> String {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(p) = std::fs::read_to_string(dir.join(file))
            && !p.trim().is_empty()
        {
            return p.trim().to_string();
        }
        assert!(Instant::now() < until, "{file} never written");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn gone(pid: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while pid_alive(pid) {
        if Instant::now() > until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_starts_streams_output_and_is_read_in_pieces() {
    let (_dir, tb) = setup();
    let began = Instant::now();
    let out = start(&tb, "for i in 1 2 3; do echo tick $i; sleep 1; done").await;
    // It answers without waiting for the command (the reads below see it
    // still running); the bound only guards against a hang.
    assert!(began.elapsed() < Duration::from_secs(15), "{out}");
    assert!(out.contains("id: j1"), "{out}");
    assert!(out.contains("pid: "), "{out}");
    assert!(out.contains("started: "), "{out}");

    let first = read(&tb, "j1", 5000).await;
    assert!(first.contains("tick 1"), "{first}");
    assert!(first.contains("running: true"), "{first}");
    // The next read returns only what is new.
    let second = read(&tb, "j1", 5000).await;
    assert!(second.contains("tick 2"), "{second}");
    assert!(!second.contains("tick 1"), "{second}");
    // Read until it ends: the exit code comes back.
    let mut last = String::new();
    for _ in 0..20 {
        last = read(&tb, "j1", 2000).await;
        if last.contains("running: false") {
            break;
        }
    }
    assert!(last.contains("running: false"), "{last}");
    assert!(last.contains("exit_code: 0"), "{last}");
    let list = job(&tb, json!({ "action": "list" })).await.unwrap();
    assert!(list.contains("id: j1"), "{list}");
    assert!(list.contains("running: false"), "{list}");
    // Each tick was read once.
    assert!(tb.jobs().list()[0].bytes >= 21);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_the_group_and_a_session_end_stops_every_job() {
    let (dir, tb) = setup();
    // A background child in the job's group: stop ends it too.
    start(&tb, "sleep 300 & echo $! > child1.pid; wait").await;
    let child = pid_in(dir.path(), "child1.pid").await;
    assert!(pid_alive(&child));
    let out = job(&tb, json!({ "action": "stop", "id": "j1" }))
        .await
        .unwrap();
    assert!(out.contains("id: j1"), "{out}");
    assert!(out.contains("exit_code: "), "{out}");
    assert!(gone(&child).await, "the group's child outlived stop");
    assert_eq!(tb.jobs().running(), 0);

    // The session's end stops every job still running.
    start(&tb, "sleep 300 & echo $! > child2.pid; wait").await;
    start(&tb, "sleep 300 & echo $! > child3.pid; wait").await;
    let (c2, c3) = (
        pid_in(dir.path(), "child2.pid").await,
        pid_in(dir.path(), "child3.pid").await,
    );
    let jobs = tb.jobs().clone();
    let stopped = tokio::task::spawn_blocking(move || jobs.stop_all())
        .await
        .unwrap();
    let ids: Vec<&str> = stopped.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(ids, ["j2", "j3"]);
    assert!(stopped.iter().all(|j| !j.running));
    assert!(gone(&c2).await && gone(&c3).await);
    // A second stop finds nothing left to stop.
    let jobs = tb.jobs().clone();
    assert!(
        tokio::task::spawn_blocking(move || jobs.stop_all())
            .await
            .unwrap()
            .is_empty()
    );

    // The last handle going ends what is left: a job never outlives it.
    let (tb2, _) = toolbox_with(dir.path(), Limits::default());
    start(&tb2, "sleep 300 & echo $! > child4.pid; wait").await;
    let c4 = pid_in(dir.path(), "child4.pid").await;
    drop(tb2);
    assert!(gone(&c4).await, "a job outlived its session");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ninth_job_is_refused_with_the_list() {
    let (_dir, tb) = setup();
    for _ in 0..8 {
        start(&tb, "sleep 300").await;
    }
    let err = job(&tb, json!({ "action": "start", "command": "sleep 300" }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("8 jobs already run"), "{err}");
    assert!(err.contains("[limits] jobs"), "{err}");
    for n in 1..=8 {
        assert!(err.contains(&format!("id: j{n}")), "{err}");
    }
    assert_eq!(tb.jobs().list().len(), 8);
    // With one stopped there is room again.
    let jobs = tb.jobs().clone();
    tokio::task::spawn_blocking(move || jobs.stop("j3"))
        .await
        .unwrap()
        .unwrap();
    assert!(start(&tb, "sleep 300").await.contains("id: j9"));
    let jobs = tb.jobs().clone();
    tokio::task::spawn_blocking(move || jobs.stop_all())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn job_output_is_redacted_and_spilled() {
    let (dir, tb) = setup();
    start(&tb, "echo key AKIAABCDEFGHIJKLMNOP; echo done").await;
    let mut text = String::new();
    for _ in 0..20 {
        text.push_str(&read(&tb, "j1", 2000).await);
        if text.contains("running: false") {
            break;
        }
    }
    assert!(text.contains("[redacted:aws]"), "{text}");
    assert!(!text.contains("AKIAABCDEFGHIJKLMNOP"), "{text}");
    assert!(text.contains("done"), "{text}");
    let tail = tb.jobs().tail("j1", 1000).unwrap();
    assert!(!tail.contains("AKIAABCDEFGHIJKLMNOP"), "{tail}");
    // The full output is in the spill file, redacted too.
    let spilled = std::fs::read_to_string(dir.path().join(".govrun/spill/job-j1.log")).unwrap();
    assert!(spilled.contains("[redacted:aws]"), "{spilled}");
    assert!(spilled.contains("done"), "{spilled}");
    assert!(!spilled.contains("AKIAABCDEFGHIJKLMNOP"), "{spilled}");
    // Output past the ring is kept in the spill file, and a read says so.
    start(
        &tb,
        "i=0; while [ $i -lt 2000 ]; do printf '%0100d\\n' $i; i=$((i+1)); done",
    )
    .await;
    // The 2000 lines may take a while on a loaded host: up to 30 s.
    let end = Instant::now() + Duration::from_secs(30);
    while tb.jobs().list()[1].running {
        assert!(Instant::now() < end, "the 2000-line job never finished");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let big = read(&tb, "j2", 0).await;
    assert!(
        big.contains("bytes not kept here"),
        "{}",
        &big[..big.len().min(300)]
    );
    assert!(big.contains(".govrun/spill/job-j2.log"));
    let len = std::fs::metadata(dir.path().join(".govrun/spill/job-j2.log"))
        .unwrap()
        .len();
    assert_eq!(len, 2000 * 101);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_command_keeps_its_slot() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        jobs: 2,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    // The leader ends at once; its background child keeps the group.
    start(&tb, "sleep 300 & echo $! > c1.pid").await;
    start(&tb, "sleep 300 & echo $! > c2.pid").await;
    let (c1, c2) = (
        pid_in(dir.path(), "c1.pid").await,
        pid_in(dir.path(), "c2.pid").await,
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(tb.jobs().running(), 2);
    let err = job(&tb, json!({ "action": "start", "command": "sleep 300" }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("2 jobs already run"), "{err}");
    // The list says so too, and a stop ends the group's child.
    assert!(tb.jobs().list().iter().all(|j| j.running));
    let jobs = tb.jobs().clone();
    let stopped = tokio::task::spawn_blocking(move || jobs.stop_all())
        .await
        .unwrap();
    assert_eq!(stopped.len(), 2);
    assert!(gone(&c1).await && gone(&c2).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_key_split_across_reads_is_never_shown() {
    let (dir, tb) = setup();
    let body = "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gun";
    start(
        &tb,
        &format!(
            "echo before; echo '-----BEGIN RSA PRIVATE KEY-----'; echo '{body}'; sleep 5; \
             echo '{body}'; echo '-----END RSA PRIVATE KEY-----'; echo after"
        ),
    )
    .await;
    // A read while the block is open (5 s) shows what came before, never
    // the key: read until "before" is there.
    let mut first = String::new();
    let end = Instant::now() + Duration::from_secs(30);
    while !first.contains("before") {
        assert!(Instant::now() < end, "never saw the output: {first}");
        first.push_str(&read(&tb, "j1", 200).await);
    }
    assert!(first.contains("running: true"), "{first}");
    assert!(!first.contains(body), "{first}");
    assert!(!first.contains("BEGIN RSA"), "{first}");
    let mut all = first.clone();
    for _ in 0..20 {
        all.push_str(&read(&tb, "j1", 2000).await);
        if all.contains("running: false") {
            break;
        }
    }
    assert!(!all.contains(body), "{all}");
    assert!(all.contains("[redacted"), "{all}");
    assert!(all.contains("after"), "{all}");
    let spilled = std::fs::read_to_string(dir.path().join(".govrun/spill/job-j1.log")).unwrap();
    assert!(!spilled.contains(body), "{spilled}");
    // A block that never ends is redacted whole when the job ends.
    start(
        &tb,
        &format!("echo '-----BEGIN PRIVATE KEY-----'; echo '{body}'"),
    )
    .await;
    let mut text = String::new();
    for _ in 0..20 {
        text.push_str(&read(&tb, "j2", 2000).await);
        if text.contains("running: false") {
            break;
        }
    }
    assert!(!text.contains(body), "{text}");
    assert!(text.contains("[redacted:private-key]"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn job_spill_goes_to_the_session_folder_owner_only() {
    use govrun_context::SpillStore;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let spill =
        std::sync::Arc::new(govrun_context::DirSpill::new(ws.join(".govrun/spill")).unwrap());
    spill.bind_session("sess-1");
    let tb = Toolbox::new(
        Limits::default(),
        govrun_tools::Fence::new(&ws).unwrap(),
        spill.clone(),
    );
    let out = start(&tb, "echo hello").await;
    assert!(out.contains(".govrun/spill/sess-1/job-j1.log"), "{out}");
    let folder = ws.join(".govrun/spill/sess-1");
    let file = folder.join("job-j1.log");
    for _ in 0..50 {
        if std::fs::read_to_string(&file)
            .unwrap_or_default()
            .contains("hello")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(std::fs::read_to_string(&file).unwrap().contains("hello"));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&folder), 0o700);
    // A link planted at the next job's name is never written through.
    let outside = ws.join("outside.txt");
    std::fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("job-j2.log")).unwrap();
    start(&tb, "echo planted").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    assert!(
        !std::fs::symlink_metadata(folder.join("job-j2.log"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // A long id is cut in the summary and the message.
    let long = "x".repeat(500);
    let err = job(&tb, json!({ "action": "read", "id": long }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.len() < 150, "{err}");
}
