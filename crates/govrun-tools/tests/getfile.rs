//! `getfile`: one governed download (the price file). Every server here
//! is a loopback fake reached through the test seam.

use std::time::Duration;

use govrun_tools::getfile::{GetError, Got, Request, Seam, USER_AGENT, get_file};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NAME: &str = "prices.test";

/// The seam: `prices.test` is the fake, which may answer on loopback
/// over plain http.
fn seam() -> Seam {
    Seam {
        resolve: vec![(NAME.to_string(), std::net::Ipv4Addr::LOCALHOST.into())],
        loopback_http: true,
    }
}

fn url(server: &MockServer, p: &str) -> String {
    format!("http://{NAME}:{}{p}", server.address().port())
}

async fn get(u: &str, etag: Option<&str>, seam: &Seam) -> Result<Got, GetError> {
    let req = Request {
        url: u,
        etag,
        last_modified: None,
    };
    get_file(&req, 1024, Duration::from_secs(2), seam).await
}

#[tokio::test]
async fn the_body_comes_back_with_its_etag_and_a_plain_client_name() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/p.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v1\"")
                .insert_header("last-modified", "Wed, 02 Dec 2026 10:00:00 GMT")
                .set_body_string("{}"),
        )
        .mount(&server)
        .await;
    let got = get(&url(&server, "/p.json"), Some("\"v0\""), &seam())
        .await
        .unwrap();
    let Got::Body {
        bytes,
        etag,
        last_modified,
    } = got
    else {
        panic!("a body")
    };
    assert_eq!(bytes, b"{}");
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert_eq!(
        last_modified.as_deref(),
        Some("Wed, 02 Dec 2026 10:00:00 GMT")
    );
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let h = &reqs[0].headers;
    assert_eq!(USER_AGENT, concat!("govrun/", env!("CARGO_PKG_VERSION")));
    assert_eq!(h.get("user-agent").unwrap(), USER_AGENT);
    assert_eq!(h.get("if-none-match").unwrap(), "\"v0\"");
    // Nothing that names the user or the machine.
    for name in h.keys() {
        let n = name.as_str();
        assert!(
            matches!(
                n,
                "user-agent" | "if-none-match" | "accept" | "host" | "accept-encoding"
            ),
            "unexpected header {n}"
        );
    }
}

#[tokio::test]
async fn a_304_is_not_modified() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;
    let got = get(&url(&server, "/p.json"), Some("\"v1\""), &seam())
        .await
        .unwrap();
    assert_eq!(got, Got::NotModified);
}

#[tokio::test]
async fn a_404_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("404: Not Found"))
        .mount(&server)
        .await;
    let e = get(&url(&server, "/p.json"), None, &seam())
        .await
        .unwrap_err();
    assert_eq!(e, GetError::NotFound(NAME.to_string()));
    assert_eq!(e.to_string(), format!("no price file at {NAME}"));
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/p.json"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "https://elsewhere.example/p.json"),
        )
        .mount(&server)
        .await;
    let e = get(&url(&server, "/p.json"), None, &seam())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("redirect"), "{e}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_body_over_the_cap_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(4096)))
        .mount(&server)
        .await;
    let e = get(&url(&server, "/p.json"), None, &seam())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("larger than"), "{e}");
}

#[tokio::test]
async fn a_slow_server_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let e = get(&url(&server, "/p.json"), None, &seam())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("timed out"), "{e}");
}

#[tokio::test]
async fn plain_http_and_loopback_are_refused_without_the_seam() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;
    // Plain http: refused before anything is sent.
    let e = get(&url(&server, "/p.json"), None, &Seam::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("https"), "{e}");
    // The name resolves to loopback, which only the seam lets through.
    let no_loop = Seam {
        resolve: seam().resolve,
        loopback_http: false,
    };
    let https = format!("https://{NAME}:{}/p.json", server.address().port());
    let e = get(&https, None, &no_loop).await.unwrap_err();
    assert!(e.to_string().contains("private"), "{e}");
    let e = get("https://127.0.0.1/p.json", None, &Seam::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("private"), "{e}");
    let e = get("https://u:p@prices.example/p.json", None, &Seam::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("user name"), "{e}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_streamed_body_over_the_cap_is_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // No Content-Length: the body comes in chunks, past the cap.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(
                b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await;
        let chunk = format!("200\r\n{}\r\n", "x".repeat(0x200));
        for _ in 0..8 {
            if sock.write_all(chunk.as_bytes()).await.is_err() {
                return;
            }
        }
        let _ = sock.write_all(b"0\r\n\r\n").await;
    });
    let u = format!("http://{NAME}:{port}/p.json");
    let e = get(&u, None, &seam()).await.unwrap_err();
    assert!(e.to_string().contains("larger than"), "{e}");
    server.abort();
}
