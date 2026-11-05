//! Proxies from the environment apply to remote providers only: a client
//! for a server on this machine (Ollama, a loopback gateway, a loopback
//! decision service) goes to it directly. The only test in this binary,
//! so setting the proxy variables touches no other test.

use govrun_provider::OllamaConfig;
use govrun_provider::pin::{is_loopback_url, proxy_rule};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn loopback_clients_ignore_proxies() {
    // A proxy that answers nothing (the discard port, closed), set before
    // any client reads the environment.
    let dead = "http://127.0.0.1:9";
    // SAFETY: the only test in this binary; no other thread reads the
    // environment yet.
    unsafe {
        for v in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(v);
        }
        for v in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            std::env::set_var(v, dead);
        }
    }
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"version\":\"0.9\"}"))
        .mount(&server)
        .await;
    let url = format!("{}/api/version", server.uri());

    // The proxy is in effect: a client that keeps it (as for a remote
    // provider) cannot reach the server.
    let remote = proxy_rule(reqwest::Client::builder(), "https://api.anthropic.com")
        .build()
        .unwrap();
    assert!(remote.get(&url).send().await.is_err());

    // A loopback client goes straight there.
    let local = proxy_rule(reqwest::Client::builder(), &server.uri())
        .build()
        .unwrap();
    assert!(local.get(&url).send().await.unwrap().status().is_success());

    // Ollama's own client does the same.
    let cfg = OllamaConfig {
        base_url: server.uri(),
        num_ctx: None,
    };
    assert!(govrun_provider::ollama::reachable(&cfg).await);

    for u in [
        "http://localhost:11434",
        "http://127.0.0.1:8080/v1",
        "http://127.8.0.1",
        "http://[::1]:11434",
    ] {
        assert!(is_loopback_url(u), "{u}");
    }
    for u in [
        "https://api.anthropic.com",
        "http://10.0.0.5:11434",
        "http://localhost.evil.example",
        "not a url",
    ] {
        assert!(!is_loopback_url(u), "{u}");
    }
}
