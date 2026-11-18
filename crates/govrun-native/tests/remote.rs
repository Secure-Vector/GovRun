//! Answering asks from another device (`[remote]`), end to end against a
//! fake ntfy server on loopback. No test opens a real network connection.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_core::remote::{RemoteOrigin, RemoteSettings};
use govrun_native::remote::ntfy::NtfyChannel;
use govrun_native::remote::{AnswerChannel, RemoteAnswer, RemoteAsk};

// ---- the fake server --------------------------------------------------

/// One request the fake saw.
#[derive(Debug, Clone)]
struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A stand-in for an ntfy server: records every request, answers a post
/// with 200, and streams queued answer lines on `GET .../json`.
struct Fake {
    addr: SocketAddr,
    reqs: Arc<Mutex<Vec<Req>>>,
    lines: Arc<Mutex<VecDeque<String>>>,
    /// `Some("allow")`: every post is answered with `allow <its id>`.
    auto: Arc<Mutex<Option<&'static str>>>,
    stop: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    /// While set, a post's response waits (a post still in flight).
    hold: Arc<AtomicBool>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Fake {
    fn start() -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let fake = Fake {
            addr,
            reqs: Arc::default(),
            lines: Arc::default(),
            auto: Arc::default(),
            stop: Arc::default(),
            connections: Arc::default(),
            hold: Arc::default(),
        };
        let hold = fake.hold.clone();
        let (reqs, lines, auto, stop, conns) = (
            fake.reqs.clone(),
            fake.lines.clone(),
            fake.auto.clone(),
            fake.stop.clone(),
            fake.connections.clone(),
        );
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { continue };
                conns.fetch_add(1, Ordering::SeqCst);
                let (reqs, lines, auto, stop, hold) = (
                    reqs.clone(),
                    lines.clone(),
                    auto.clone(),
                    stop.clone(),
                    hold.clone(),
                );
                std::thread::spawn(move || serve(s, reqs, lines, auto, stop, hold));
            }
        });
        fake
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}/{path}", self.addr)
    }

    fn requests(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }

    fn posts(&self) -> Vec<Req> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect()
    }

    /// Queues a message text for the answers stream (`RAW:` sends the
    /// rest as the line itself).
    fn push(&self, line: &str) {
        self.lines.lock().unwrap().push_back(line.to_string());
    }

    fn settings(&self, enabled: bool) -> RemoteSettings {
        let mut s = Fake::settings_for(&self.url("govrun-ask"), enabled);
        s.answers_url = self.url("govrun-answers");
        s
    }

    fn settings_for(url: &str, enabled: bool) -> RemoteSettings {
        RemoteSettings {
            enabled,
            channel: "ntfy".into(),
            url: url.to_string(),
            answers_url: format!("{url}-answers"),
            token_env: Some("GOVRUN_TEST_NTFY_TOKEN".into()),
            answer_token_env: Some("GOVRUN_TEST_NTFY_ANSWER_TOKEN".into()),
            wait: Duration::from_secs(600),
            include: vec![RemoteOrigin::Policy],
        }
    }
}

fn serve(
    s: TcpStream,
    reqs: Arc<Mutex<Vec<Req>>>,
    lines: Arc<Mutex<VecDeque<String>>>,
    auto: Arc<Mutex<Option<&'static str>>>,
    stop: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
            break;
        }
        if let Some((k, v)) = l.trim_end().split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    let _ = r.read_exact(&mut body);
    let req = Req {
        method: method.clone(),
        target,
        headers,
        body: String::from_utf8_lossy(&body).to_string(),
    };
    reqs.lock().unwrap().push(req.clone());
    let mut w = s;
    if method == "POST" {
        let until = Instant::now() + Duration::from_secs(10);
        while hold.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(word) = *auto.lock().unwrap()
            && let Some(id) = req
                .header("Actions")
                .and_then(|a| a.split("body=allow ").nth(1))
                .and_then(|r| r.split(',').next())
        {
            lines
                .lock()
                .unwrap()
                .push_back(format!("{word} {}", id.trim()));
        }
        let _ = w.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        return;
    }
    let _ = w.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n",
    );
    let _ = w.write_all(b"{\"id\":\"o1\",\"event\":\"open\",\"topic\":\"a\"}\n");
    let _ = w.flush();
    let until = Instant::now() + Duration::from_secs(30);
    let mut n = 0;
    while !stop.load(Ordering::SeqCst) && Instant::now() < until {
        let next = lines.lock().unwrap().pop_front();
        match next {
            Some(l) => {
                n += 1;
                let line = match l.strip_prefix("RAW:") {
                    Some(raw) => format!("{raw}\n"),
                    None => format!(
                        "{}\n",
                        serde_json::json!({"id": format!("m{n}"), "time": 0, "event": "message", "topic": "a", "message": l})
                    ),
                };
                if w.write_all(line.as_bytes())
                    .and_then(|_| w.flush())
                    .is_err()
                {
                    return;
                }
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn ask(id: &str) -> RemoteAsk {
    RemoteAsk {
        id: id.into(),
        tool: "bash".into(),
        summary: "rm -rf build".into(),
        reason: "destructive shell".into(),
        session_label: "shop".into(),
    }
}

fn no_token() -> govrun_native::remote::ntfy::TokenLookup {
    Arc::new(|_| None)
}

fn collect(rx: &std::sync::mpsc::Receiver<RemoteAnswer>, n: usize) -> Vec<(String, bool)> {
    let mut got = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    while got.len() < n && Instant::now() < until {
        if let Ok(a) = rx.recv_timeout(Duration::from_millis(100)) {
            assert_eq!(a.via, "remote:ntfy");
            got.push((a.id, a.allow));
        }
    }
    got
}

// ---- the channel ------------------------------------------------------

#[test]
fn a_post_carries_two_http_actions_and_the_token_only_when_set() {
    let fake = Fake::start();
    let ch = NtfyChannel::with_lookup(&fake.settings(true), no_token());
    ch.post(&ask("abc123")).unwrap();
    ch.close("abc123");
    let posts = fake.posts();
    assert_eq!(posts.len(), 1);
    let p = &posts[0];
    assert_eq!(p.target, "/govrun-ask");
    assert_eq!(p.header("Title"), Some("GovRun ask"));
    assert_eq!(p.header("Priority"), Some("high"));
    assert_eq!(p.header("Tags"), Some("lock"));
    let answers = fake.url("govrun-answers");
    assert_eq!(
        p.header("Actions").unwrap(),
        format!(
            "http, Approve, {answers}, method=POST, body=allow abc123, clear=true; \
             http, Deny, {answers}, method=POST, body=deny abc123, clear=true"
        )
    );
    assert_eq!(p.header("Authorization"), None);
    assert_eq!(p.body, "bash · rm -rf build\ndestructive shell\nshop");

    // The user token goes on our own request only; the buttons carry
    // only the answers-only token, and none when it is unset.
    let ch = NtfyChannel::with_lookup(
        &fake.settings(true),
        Arc::new(|name| match name {
            "GOVRUN_TEST_NTFY_TOKEN" => Some("tk_user_rw_1".to_string()),
            "GOVRUN_TEST_NTFY_ANSWER_TOKEN" => Some("tk_answer_wo_1".to_string()),
            _ => None,
        }),
    );
    ch.post(&ask("def456")).unwrap();
    ch.close("def456");
    let p = fake.posts().pop().unwrap();
    assert_eq!(p.header("Authorization"), Some("Bearer tk_user_rw_1"));
    let actions = p.header("Actions").unwrap();
    assert!(!actions.contains("tk_user_rw_1"), "{actions}");
    assert_eq!(
        actions
            .matches("headers.Authorization=Bearer tk_answer_wo_1")
            .count(),
        2
    );
    let ch = NtfyChannel::with_lookup(
        &fake.settings(true),
        Arc::new(|name| (name == "GOVRUN_TEST_NTFY_TOKEN").then(|| "tk_user_rw_2".to_string())),
    );
    ch.post(&ask("ghi789")).unwrap();
    ch.close("ghi789");
    let p = fake.posts().pop().unwrap();
    assert_eq!(p.header("Authorization"), Some("Bearer tk_user_rw_2"));
    let actions = p.header("Actions").unwrap();
    assert!(
        !actions.contains("tk_user_rw_2") && !actions.contains("Authorization"),
        "{actions}"
    );
}

#[test]
fn the_same_token_value_in_both_variables_is_never_sent() {
    let fake = Fake::start();
    let ch = NtfyChannel::with_lookup(
        &fake.settings(true),
        Arc::new(|name| {
            matches!(
                name,
                "GOVRUN_TEST_NTFY_TOKEN" | "GOVRUN_TEST_NTFY_ANSWER_TOKEN"
            )
            .then(|| "tk_same_value_9".to_string())
        }),
    );
    let e = ch.post(&ask("same0001")).unwrap_err();
    assert!(e.to_string().contains("same token"), "{e}");
    assert!(fake.requests().is_empty(), "nothing was sent");
}

#[test]
fn an_ask_closed_while_its_post_is_in_flight_never_opens_the_stream() {
    let fake = Fake::start();
    fake.hold.store(true, Ordering::SeqCst);
    let ch = Arc::new(NtfyChannel::with_lookup(&fake.settings(true), no_token()));
    let c2 = ch.clone();
    let post = std::thread::spawn(move || c2.post(&ask("race0001")));
    let until = Instant::now() + Duration::from_secs(30);
    while fake.posts().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fake.posts().len(), 1, "the post reached the server");
    // Answered here before the server answered the post.
    ch.close("race0001");
    fake.hold.store(false, Ordering::SeqCst);
    post.join().unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        fake.requests().iter().all(|r| r.method != "GET"),
        "no stream was opened for a closed ask"
    );
}

#[test]
fn the_answers_stream_answers_once_and_ignores_unknown_and_malformed_lines() {
    let fake = Fake::start();
    let ch = NtfyChannel::with_lookup(&fake.settings(true), no_token());
    let rx = ch.answers();
    ch.post(&ask("aaaa1111")).unwrap();
    ch.post(&ask("bbbb2222")).unwrap();
    for l in [
        "hello",
        "RAW:not json at all",
        "RAW:{\"event\":\"keepalive\"}",
        "allow zzzz9999",
        "allow aaaa1111 now",
        "allow aaaa1111",
        "deny aaaa1111",
        "deny bbbb2222",
    ] {
        fake.push(l);
    }
    assert_eq!(
        collect(&rx, 2),
        vec![
            ("aaaa1111".to_string(), true),
            ("bbbb2222".to_string(), false)
        ]
    );
    // The repeat for an answered ask never comes through.
    assert!(rx.recv_timeout(Duration::from_millis(400)).is_err());
    // Counted: hello, not json, the unknown id, the extra word, the repeat.
    let until = Instant::now() + Duration::from_secs(5);
    while ch.dropped() < 5 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ch.dropped(), 5);
    let get = fake
        .requests()
        .into_iter()
        .find(|r| r.method == "GET")
        .unwrap();
    assert!(
        get.target.starts_with("/govrun-answers/json?since="),
        "{}",
        get.target
    );
}

// ---- the harness ------------------------------------------------------

use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::pane::Item;
use govrun_native::{HarnessArgs, ProviderFactory, Setup, Step, run_child_with};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

/// Answers from a script, then `done`.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

fn usage() -> Usage {
    Usage {
        input: 120,
        output: 10,
        cache_read: 0,
        cache_write: 0,
    }
}

fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn tool(id: &str, name: &str, input: Value) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
        }],
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join("build")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    Rig {
        _dir: dir,
        ws,
        audit,
    }
}

fn factory(script: Vec<Response>) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    Arc::new(move |info: &ModelInfo| {
        Ok(Arc::new(Scripted {
            model: info.clone(),
            script: script.clone(),
        }) as Arc<dyn Provider>)
    })
}

/// One `rm -rf build` (a policy ask), then a closing line.
fn clean_script(command: &str) -> Vec<Response> {
    vec![
        tool("c1", "bash", json!({ "command": command })),
        text("Finished."),
    ]
}

fn setup(r: &Rig, script: Vec<Response>, remote: Option<RemoteSettings>) -> Setup {
    let mut s = Setup::new(
        HarnessArgs {
            cwd: r.ws.clone(),
            enforce: true,
            ..HarnessArgs::default()
        },
        r.audit.clone(),
        factory(script),
    );
    s.standalone = true;
    s.version = "0.1.0".to_string();
    s.budget = Some(Default::default());
    s.limit_wait = Some(Default::default());
    s.remote = remote;
    s
}

struct Run {
    out: govrun_native::QueueOutcome,
    progress: Vec<String>,
}

fn queue(r: &Rig, command: &str, remote: Option<RemoteSettings>) -> Run {
    let progress = Mutex::new(Vec::<String>::new());
    let out = govrun_native::run_queue(
        setup(r, clean_script(command), remote),
        vec!["clean the build dir".to_string()],
        &|l: &str| progress.lock().unwrap().push(l.to_string()),
    )
    .unwrap();
    Run {
        out,
        progress: progress.into_inner().unwrap(),
    }
}

fn resolved_via(events: &[Event]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AskResolved { via, .. } => Some(via.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn remote_off_never_connects_even_when_an_ask_is_raised() {
    let fake = Fake::start();
    let r = rig();
    let run = queue(&r, "rm -rf build", Some(fake.settings(false)));
    assert!(
        run.progress
            .iter()
            .any(|l| l.ends_with(" · denied: nobody to answer")),
        "{:#?}",
        run.progress
    );
    let r2 = rig();
    queue(&r2, "rm -rf build", None);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
    assert!(fake.requests().is_empty());
}

#[test]
fn headless_a_policy_ask_goes_out_once_redacted_and_the_phone_allows_it() {
    let fake = Fake::start();
    *fake.auto.lock().unwrap() = Some("allow");
    let r = rig();
    let key = format!("sk-ant-api03-{}", "Zq9x".repeat(20));
    let mut s = fake.settings(true);
    s.wait = Duration::from_secs(30);
    let run = queue(&r, &format!("rm -rf build # {key}"), Some(s));
    let posts = fake.posts();
    assert_eq!(posts.len(), 1, "{posts:#?}");
    let p = &posts[0];
    assert!(!p.body.contains(&key), "{}", p.body);
    assert!(
        p.body.starts_with("bash · rm -rf build # [redacted"),
        "{}",
        p.body
    );
    assert_eq!(p.header("Authorization"), None, "no token variable set");
    let actions = p.header("Actions").unwrap();
    assert_eq!(actions.matches("http, ").count(), 2, "{actions}");
    assert!(!r.ws.join("build").exists(), "the allowed call ran");
    assert!(
        run.progress
            .iter()
            .any(|l| l.ends_with("allowed from phone (ntfy)")),
        "{:#?}",
        run.progress
    );
    assert_eq!(
        resolved_via(&run.out.events),
        vec![Some("remote:ntfy".to_string())]
    );
    assert!(
        run.out
            .lines
            .iter()
            .any(|l| l.ends_with("· from phone (ntfy)")),
        "{:#?}",
        run.out.lines
    );
    // One-time: no session or project rule was written.
    assert!(!r.ws.join(".govrun/policy.toml").exists());
}

#[test]
fn headless_a_deny_from_the_phone_denies() {
    let fake = Fake::start();
    *fake.auto.lock().unwrap() = Some("deny");
    let r = rig();
    let mut s = fake.settings(true);
    s.wait = Duration::from_secs(30);
    let run = queue(&r, "rm -rf build", Some(s));
    assert!(r.ws.join("build").exists(), "the denied call never ran");
    assert!(
        run.progress
            .iter()
            .any(|l| l.ends_with("denied from phone (ntfy)")),
        "{:#?}",
        run.progress
    );
}

#[test]
fn headless_waits_for_the_phone_then_denies_with_the_timeout() {
    let fake = Fake::start();
    let r = rig();
    let mut s = fake.settings(true);
    s.wait = Duration::from_secs(1);
    let started = Instant::now();
    let run = queue(&r, "rm -rf build", Some(s));
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(r.ws.join("build").exists());
    assert!(
        run.progress
            .iter()
            .any(|l| l.contains("waiting up to 1s for an answer from your phone")),
        "{:#?}",
        run.progress
    );
    assert!(
        run.progress
            .iter()
            .any(|l| l.starts_with("ask · ") && l.ends_with(" · denied: no answer within 1s")),
        "{:#?}",
        run.progress
    );
    assert!(run.out.events.iter().any(|e| matches!(
        &e.kind,
        EventKind::Verdict { reason: Some(r), .. } if r == "unattended: no answer within 1s"
    )));
    assert!(
        run.out
            .lines
            .iter()
            .any(|l| l.ends_with("→ denied: no answer within 1s")),
        "{:#?}",
        run.out.lines
    );
    assert_eq!(fake.posts().len(), 1);
}

/// An in-memory channel: records posts; a closed ask gets a late
/// `allow` (the phone answered after this machine did).
struct LateChannel {
    posted: Mutex<Vec<RemoteAsk>>,
    tx: Mutex<std::sync::mpsc::Sender<RemoteAnswer>>,
    rx: Mutex<Option<std::sync::mpsc::Receiver<RemoteAnswer>>>,
}

impl AnswerChannel for LateChannel {
    fn post(&self, ask: &RemoteAsk) -> Result<(), govrun_native::remote::RemoteError> {
        self.posted.lock().unwrap().push(ask.clone());
        Ok(())
    }
    fn answers(&self) -> std::sync::mpsc::Receiver<RemoteAnswer> {
        self.rx.lock().unwrap().take().unwrap()
    }
    fn close(&self, id: &str) {
        let _ = self.tx.lock().unwrap().send(RemoteAnswer {
            id: id.to_string(),
            allow: true,
            via: "remote:ntfy".into(),
            at: std::time::SystemTime::now(),
        });
    }
}

#[test]
fn a_late_phone_answer_after_a_local_answer_is_dropped_and_audited() {
    let r = rig();
    let (tx, rx) = std::sync::mpsc::channel();
    let ch = Arc::new(LateChannel {
        posted: Mutex::default(),
        tx: Mutex::new(tx),
        rx: Mutex::new(Some(rx)),
    });
    let mut s = setup(
        &r,
        clean_script("rm -rf build"),
        Some(Fake::settings_for("http://127.0.0.1:9/t", true)),
    );
    s.remote_channel = Some(ch.clone());
    let mut h = govrun_native::prepare(s).unwrap();
    h.submit("clean the build dir");
    h.settle(Duration::from_secs(20));
    let a = h.pane.ask.clone().expect("an ask waits");
    let until = Instant::now() + Duration::from_secs(5);
    while ch.posted.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ch.posted.lock().unwrap().len(), 1);
    assert_ne!(
        ch.posted.lock().unwrap()[0].id,
        a.ask_id,
        "the call id never leaves"
    );
    // Denied here; the phone's allow comes after it.
    h.answer(&a.ask_id, false);
    h.settle(Duration::from_secs(20));
    h.pump();
    assert!(
        h.pane.items.iter().any(|i| matches!(i,
            Item::Info(l) if l.starts_with("remote · a late answer from the phone was dropped"))),
        "the transcript says so"
    );
    assert!(r.ws.join("build").exists(), "the late allow did not run it");
    let (events, _, _) =
        h.finish_with_receipt(govrun_native::Finish::Completed, Duration::from_secs(10));
    assert!(events.iter().any(|e| matches!(&e.kind,
        EventKind::Flag { rule, what, .. } if rule == "remote" && what.contains("late allow from the phone was dropped"))));
    assert_eq!(resolved_via(&events), vec![None]);
}

#[test]
fn remote_on_without_a_url_is_refused_and_setup_writes_nothing() {
    let r = rig();
    let out = run_child_with(
        setup(&r, vec![], None),
        vec![
            Step::Input("/remote on".into()),
            Step::Input("/remote".into()),
            Step::Input("/remote setup".into()),
        ],
    )
    .unwrap();
    let info: Vec<String> = out
        .pane
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Info(l) => Some(l.clone()),
            _ => None,
        })
        .collect();
    assert!(
        info.iter()
            .any(|l| l.starts_with("remote · cannot turn on")),
        "{info:#?}"
    );
    assert!(
        info.iter().any(|l| l.starts_with("remote · off")),
        "{info:#?}"
    );
    assert!(
        info.iter()
            .any(|l| l.starts_with("url = \"https://ntfy.sh/govrun-"))
    );
    assert!(!r.ws.join(".govrun/policy.toml").exists());
}

#[test]
fn a_floor_ask_never_posts_even_with_every_origin_included() {
    let fake = Fake::start();
    *fake.auto.lock().unwrap() = Some("allow");
    let r = rig();
    let mut s = fake.settings(true);
    s.include = vec![
        RemoteOrigin::Policy,
        RemoteOrigin::App,
        RemoteOrigin::Hook,
        RemoteOrigin::Session,
    ];
    s.wait = Duration::from_secs(30);
    let run = queue(&r, "sudo apt-get install jq", Some(s));
    assert!(
        run.progress
            .iter()
            .any(|l| l.ends_with(" · denied: nobody to answer")),
        "{:#?}",
        run.progress
    );
    // The floor asked (its verdict row), and still nothing left.
    assert!(
        run.out.events.iter().any(|e| matches!(&e.kind,
            EventKind::Verdict { rule: Some(r), .. } if r.starts_with("floor · "))),
        "a floor verdict row"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(fake.posts().is_empty(), "{:#?}", fake.posts());
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
}

/// Every file under `dir`, as text where it reads as text.
fn all_text(dir: &std::path::Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p) {
                out.push_str(&String::from_utf8_lossy(&b));
            }
        }
    }
    out
}

#[test]
fn the_tokens_never_reach_the_audit_the_receipt_the_pane_or_any_file() {
    const USER: &str = "tk_user_secret_7731";
    const ANSWER: &str = "tk_answer_secret_7732";
    let fake = Fake::start();
    *fake.auto.lock().unwrap() = Some("allow");
    let r = rig();
    let settings = fake.settings(true);
    let ch = Arc::new(NtfyChannel::with_lookup(
        &settings,
        Arc::new(|name| match name {
            "GOVRUN_TEST_NTFY_TOKEN" => Some(USER.to_string()),
            "GOVRUN_TEST_NTFY_ANSWER_TOKEN" => Some(ANSWER.to_string()),
            _ => None,
        }),
    ));
    let mut s = setup(&r, clean_script("rm -rf build"), Some(settings));
    s.remote_channel = Some(ch);
    let mut h = govrun_native::prepare(s).unwrap();
    h.submit("clean the build dir");
    let until = Instant::now() + Duration::from_secs(20);
    let answered = |h: &govrun_native::Harness| {
        h.pane.items.iter().any(|i| {
            matches!(i,
            Item::Info(l) if l.ends_with("allowed from phone (ntfy)"))
        })
    };
    while !answered(&h) && Instant::now() < until {
        h.settle(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(answered(&h), "the phone's allow came through");
    h.settle(Duration::from_secs(20));
    let pane = format!("{:?}", h.pane.items);
    let (events, exit, receipt) =
        h.finish_with_receipt(govrun_native::Finish::Completed, Duration::from_secs(10));
    let surfaces = [
        ("pane", pane),
        ("audit", serde_json::to_string(&events).unwrap()),
        ("exit", exit.join("\n")),
        ("receipt", receipt.map(|r| r.markdown()).unwrap_or_default()),
        ("files", all_text(r._dir.path())),
    ];
    for (name, text) in &surfaces {
        assert!(!text.is_empty() || *name == "exit", "{name} is empty");
        for t in [USER, ANSWER] {
            assert!(!text.contains(t), "{t} in the {name}");
        }
    }
    // The server got them where they belong.
    let p = &fake.posts()[0];
    assert_eq!(p.header("Authorization"), Some(&*format!("Bearer {USER}")));
    assert!(p.header("Actions").unwrap().contains(ANSWER));
}

/// A channel that records posts and never answers.
#[derive(Default)]
struct Silent {
    posted: Mutex<Vec<String>>,
}

impl AnswerChannel for Silent {
    fn post(&self, ask: &RemoteAsk) -> Result<(), govrun_native::remote::RemoteError> {
        self.posted.lock().unwrap().push(ask.id.clone());
        Ok(())
    }
    fn answers(&self) -> std::sync::mpsc::Receiver<RemoteAnswer> {
        std::sync::mpsc::channel().1
    }
}

/// An ask that ends without an answer (Ctrl-C) is closed on the phone
/// side too: nothing waits on the phone any more.
#[test]
fn a_cancelled_ask_no_longer_waits_on_the_phone() {
    let r = rig();
    let mut s = setup(
        &r,
        clean_script("rm -rf build"),
        Some(Fake::settings_for("http://127.0.0.1:9/x", true)),
    );
    s.standalone = true;
    let ch = Arc::new(Silent::default());
    s.remote_channel = Some(ch.clone());
    let mut h = govrun_native::prepare(s).unwrap();
    h.submit("clean the build dir");
    let until = Instant::now() + Duration::from_secs(20);
    let mut id = None;
    while id.is_none() && Instant::now() < until {
        h.pump_wait(Duration::from_millis(20));
        id = h
            .pane
            .ask
            .as_ref()
            .map(|a| a.ask_id.clone())
            .filter(|i| h.remote_waits_on(i));
    }
    let id = id.expect("the ask went to the phone");
    while ch.posted.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ch.posted.lock().unwrap().len(), 1);
    assert_eq!(h.remote_open(), 1);
    h.cancel();
    h.settle(Duration::from_secs(10));
    assert!(!h.remote_waits_on(&id));
    assert_eq!(h.remote_open(), 0);
    let _ = h.finish_quiet(govrun_native::Finish::Interrupted, Duration::from_secs(10));
}
