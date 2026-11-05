//! The remote channel never goes through a proxy from the environment: a
//! process of its own, since it sets the proxy variables.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_core::remote::{RemoteOrigin, RemoteSettings};
use govrun_native::remote::AnswerChannel;
use govrun_native::remote::RemoteAsk;
use govrun_native::remote::ntfy::NtfyChannel;

#[test]
fn a_post_ignores_proxy_variables_and_reaches_the_server_it_names() {
    // SAFETY: this test binary holds this one test; nothing else reads
    // the environment while it is changed.
    unsafe {
        for k in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            std::env::set_var(k, "http://127.0.0.1:9");
        }
        for k in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(k);
        }
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut first = String::new();
            let _ = r.read_line(&mut first);
            s2.lock().unwrap().push(first);
            let mut w = s;
            let _ =
                w.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    let settings = RemoteSettings {
        enabled: true,
        channel: "ntfy".into(),
        url: format!("http://{addr}/ask"),
        answers_url: format!("http://{addr}/answers"),
        token_env: None,
        answer_token_env: None,
        wait: Duration::from_secs(600),
        include: vec![RemoteOrigin::Policy],
    };
    let ch = NtfyChannel::with_lookup(&settings, Arc::new(|_| None));
    let ask = RemoteAsk {
        id: "proxy01".into(),
        tool: "bash".into(),
        summary: "ls".into(),
        reason: "r".into(),
        session_label: "s".into(),
    };
    ch.post(&ask).expect("posted straight to the server");
    ch.close("proxy01");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().any(|l| l.starts_with("POST /ask ")), "{seen:?}");
}
