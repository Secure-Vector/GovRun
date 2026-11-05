mod common;

use common::{call, toolbox_with};
use govrun_tools::{Limits, ToolError, Toolbox};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn toolbox(allow: &[&str], max: usize) -> (tempfile::TempDir, Toolbox) {
    let dir = tempfile::tempdir().unwrap();
    // The user's list: only it can open a loopback address.
    let limits = Limits {
        user_allow: allow.iter().map(|s| s.to_string()).collect(),
        fetch_max_bytes: max,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    (dir, tb)
}

#[tokio::test]
async fn allowed_host_returns_stripped_text() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/doc"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "<html><head><style>p{}</style><script>alert(1)</script></head>\
             <body><h1>Title</h1><p>Hello &amp; welcome</p><!-- hidden --></body></html>",
            "text/html; charset=utf-8",
        ))
        .mount(&server)
        .await;
    let (_d, tb) = toolbox(&["127.0.0.1"], 1 << 20);
    let out = tb
        .run(&call(
            "fetch",
            json!({"url": format!("{}/doc", server.uri())}),
        ))
        .await
        .unwrap();
    assert!(out.text.contains("Title\n"), "{}", out.text);
    assert!(out.text.contains("Hello & welcome"));
    assert!(!out.text.contains("alert"));
    assert!(!out.text.contains("hidden"));
    assert!(out.summary.contains("text/html"));
    assert!(out.summary.contains("/doc"));
    let intent = tb
        .intent(&call(
            "fetch",
            json!({"url": format!("{}/doc", server.uri())}),
        ))
        .unwrap();
    assert_eq!(intent.network.as_deref(), Some("127.0.0.1"));
}

#[tokio::test]
async fn disallowed_host_is_denied_without_a_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (_d, tb) = toolbox(&["127.0.0.1"], 1 << 20);
    let r = tb
        .run(&call("fetch", json!({"url": "http://blocked.example/x"})))
        .await;
    assert!(matches!(r, Err(ToolError::EgressDenied(h)) if h == "blocked.example"));
    let (_d, off) = toolbox(&[], 1 << 20);
    let r = off.run(&call("fetch", json!({"url": server.uri()}))).await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))));
    let r = off
        .run(&call("fetch", json!({"url": "file:///etc/passwd"})))
        .await;
    assert!(matches!(r, Err(ToolError::BadInput(_))));
}

#[tokio::test]
async fn redirect_to_disallowed_host_is_denied_at_hop_two() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "http://evil.example/steal"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (_d, tb) = toolbox(&["127.0.0.1"], 1 << 20);
    let r = tb
        .run(&call(
            "fetch",
            json!({"url": format!("{}/start", server.uri())}),
        ))
        .await;
    // Not followed: the refusal names the target so it can be fetched on
    // its own (through the gate).
    assert!(
        matches!(&r, Err(ToolError::EgressDenied(h))
            if h.contains("http://evil.example/steal") && h.contains("not followed")),
        "{r:?}"
    );
}

#[tokio::test]
async fn allowed_redirect_is_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", "/b"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_string("final"))
        .mount(&server)
        .await;
    let (_d, tb) = toolbox(&["127.0.0.1"], 1 << 20);
    let out = tb
        .run(&call(
            "fetch",
            json!({"url": format!("{}/a", server.uri())}),
        ))
        .await
        .unwrap();
    assert!(out.text.contains("final"));
    assert!(out.summary.contains("/b"));
}

#[tokio::test]
async fn body_stops_at_cap() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(10_000)))
        .mount(&server)
        .await;
    let (_d, tb) = toolbox(&["127.0.0.1"], 100);
    let out = tb
        .run(&call("fetch", json!({"url": server.uri()})))
        .await
        .unwrap();
    assert!(out.text.contains(&"x".repeat(100)));
    assert!(!out.text.contains(&"x".repeat(101)));
    assert!(out.text.contains("[… body stopped at 100 bytes]"));
    let out = tb
        .run(&call(
            "fetch",
            json!({"url": server.uri(), "max_bytes": 10}),
        ))
        .await
        .unwrap();
    assert!(out.text.contains("[… body stopped at 10 bytes]"));
}

#[tokio::test]
async fn loopback_is_refused_unless_listed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let port = server.address().port();
    // The name is allowed, but it resolves to a loopback address that is not.
    let (_d, tb) = toolbox(&["localhost"], 1 << 20);
    let r = tb
        .run(&call(
            "fetch",
            json!({"url": format!("http://localhost:{port}/")}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))), "{r:?}");
    // A wildcard does not let an IP literal through either.
    let (_d, tb) = toolbox(&["*.example"], 1 << 20);
    let r = tb
        .run(&call(
            "fetch",
            json!({"url": format!("http://127.0.0.1:{port}/")}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))));
}

#[test]
fn host_rules() {
    use govrun_tools::tools::fetch::{host_allowed, is_private};
    let allow = vec!["docs.rs".to_string(), "*.github.com".to_string()];
    assert!(host_allowed("docs.rs", &allow));
    assert!(host_allowed("api.github.com", &allow));
    assert!(!host_allowed("github.com", &allow));
    assert!(!host_allowed("evilgithub.com", &allow));
    assert!(!host_allowed("docs.rs.evil.com", &allow));
    for ip in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.0.1",
        "169.254.169.254",
        "::1",
        "fe80::1",
        "fd00::1",
        "100.64.0.1",
        "::ffff:127.0.0.1",
    ] {
        assert!(is_private(ip.parse().unwrap()), "{ip}");
    }
    assert!(!is_private("93.184.216.34".parse().unwrap()));
}

#[test]
fn embedded_and_legacy_v6_ranges_are_private() {
    use govrun_tools::tools::fetch::is_private;
    for ip in [
        "64:ff9b::7f00:1",
        "64:ff9b::a00:1",
        "2002:7f00:1::",
        "2002:c0a8:101::1",
        "::127.0.0.1",
        "::10.0.0.1",
        "fec0::1",
        "64:ff9b:1::5db8:d822",
        "2001:0:c0a8:101::ffff:ffff",
        "2001:0:5db8:d822::80ff:fffe",
    ] {
        assert!(is_private(ip.parse().unwrap()), "{ip}");
    }
    assert!(!is_private("64:ff9b::5db8:d822".parse().unwrap()));
    assert!(!is_private("2002:5db8:d822::1".parse().unwrap()));
    // Teredo with a public server and a public (inverted) client address.
    assert!(!is_private("2001:0:5db8:d822::a247:2dcb".parse().unwrap()));
}

#[test]
fn https_to_http_redirect_is_refused() {
    use govrun_tools::tools::fetch::redirect_allowed;
    let u = |s: &str| reqwest::Url::parse(s).unwrap();
    assert!(!redirect_allowed(
        &u("https://a.test/"),
        &u("http://a.test/")
    ));
    assert!(redirect_allowed(
        &u("http://a.test/"),
        &u("https://a.test/")
    ));
    assert!(redirect_allowed(
        &u("https://a.test/"),
        &u("https://b.test/")
    ));
}

#[test]
fn unclosed_script_is_dropped_to_the_end() {
    use govrun_tools::tools::fetch::html_to_text;
    assert_eq!(
        html_to_text("<p>Keep</p><script>var secret = 1; never closed"),
        "Keep"
    );
    assert_eq!(html_to_text("<p>A</p><style>p{} <p>B</p>"), "A");
}

// ---- the web with consent, and search --------------------------------------

use govrun_core::config::{SearchProvider, SearchSettings};
use govrun_tools::WebNeed;
use govrun_tools::fence::WebGrants;
use govrun_tools::tools::search::SearchTool;
use wiremock::matchers::{header, query_param};

/// A toolbox whose `names` resolve through the test seam (to loopback,
/// or to the second loopback address for names starting `private`);
/// `repo` is the repository's `[egress] allow`, `user` the user's.
fn web_toolbox(
    repo: &[&str],
    user: &[&str],
    names: &[&str],
    web: WebGrants,
) -> (tempfile::TempDir, Toolbox) {
    let dir = tempfile::tempdir().unwrap();
    let to_vec = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let limits = Limits {
        egress_allow: to_vec(repo),
        user_allow: to_vec(user),
        resolve_override: names
            .iter()
            .map(|n| {
                let ip = if n.starts_with("private") {
                    std::net::Ipv4Addr::new(127, 0, 0, 2)
                } else {
                    std::net::Ipv4Addr::LOCALHOST
                };
                (n.to_string(), ip.into())
            })
            .collect(),
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    (dir, tb.with_web_grants(web))
}

/// The loopback address on the user's list, so the fakes answer.
const LOOP: &str = "127.0.0.1";
const NAMES: [&str; 4] = ["site.test", "www.site.test", "other.test", "private.test"];

async fn redirects() -> (MockServer, u16) {
    let server = MockServer::start().await;
    let port = server.address().port();
    let to = |p: &str, loc: String| {
        Mock::given(method("GET"))
            .and(path(p.to_string()))
            .respond_with(ResponseTemplate::new(302).insert_header("location", loc.as_str()))
    };
    let ok = |p: &str, body: &str| {
        Mock::given(method("GET"))
            .and(path(p.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
    };
    to("/docs", "/docs/".into()).mount(&server).await;
    ok("/docs/", "docs page").mount(&server).await;
    to("/apex", format!("http://www.site.test:{port}/final"))
        .mount(&server)
        .await;
    ok("/final", "final page").mount(&server).await;
    to("/away", format!("http://other.test:{port}/x?token=abc123"))
        .mount(&server)
        .await;
    ok("/x", "other page").mount(&server).await;
    to("/inside", format!("http://private.test:{port}/x"))
        .mount(&server)
        .await;
    to("/cred", format!("http://u:p@site.test:{port}/docs/"))
        .mount(&server)
        .await;
    to(
        "/sec",
        format!("http://site.test:{port}/docs/?k=ghp%5Fabcdefghijklmnopqrstuvwxyz0123456789"),
    )
    .mount(&server)
    .await;
    for i in 0..6 {
        to(&format!("/r{i}"), format!("/r{}", i + 1))
            .mount(&server)
            .await;
    }
    ok("/r6", "end of chain").mount(&server).await;
    (server, port)
}

async fn get(tb: &Toolbox, url: &str) -> Result<govrun_tools::ToolOutcome, ToolError> {
    tb.run(&call("fetch", json!({ "url": url }))).await
}

fn denied(r: &Result<govrun_tools::ToolOutcome, ToolError>, want: &str) -> bool {
    matches!(r, Err(ToolError::EgressDenied(h)) if h.contains(want))
}

#[tokio::test]
async fn a_new_site_runs_once_granted_and_only_the_users_list_skips_the_ask() {
    let (_server, port) = redirects().await;
    let url = format!("http://site.test:{port}/docs/");
    let (_d, tb) = web_toolbox(&[], &[LOOP], &NAMES, WebGrants::asking());
    let intent = tb.intent(&call("fetch", json!({ "url": url }))).unwrap();
    let ask = WebNeed::Ask {
        host: "site.test".into(),
    };
    assert_eq!(tb.web_need(&intent), ask);
    let r = get(&tb, &url).await;
    assert!(
        matches!(&r, Err(ToolError::EgressDenied(h)) if h == "site.test"),
        "{r:?}"
    );
    tb.fence().web().grant("site.test");
    assert_eq!(tb.web_need(&intent), WebNeed::Ready);
    assert!(get(&tb, &url).await.unwrap().text.contains("docs page"));
    // A subagent shares the grant and never asks for a new one.
    let sub = tb.with_allowlist(&["fetch"]);
    assert_eq!(sub.web_need(&intent), WebNeed::Ready);
    let other = sub
        .intent(&call("fetch", json!({ "url": "https://other.test/" })))
        .unwrap();
    assert_eq!(
        sub.web_need(&other),
        WebNeed::Refused {
            host: "other.test".into()
        }
    );
    // A host only on the repository's list still asks, and does not run;
    // on the user's list it does neither.
    let (_d, repo) = web_toolbox(&["site.test"], &[LOOP], &NAMES, WebGrants::asking());
    assert_eq!(repo.web_need(&intent), ask);
    assert!(denied(&get(&repo, &url).await, "site.test"));
    let (_d, user) = web_toolbox(&[], &[LOOP, "site.test"], &NAMES, WebGrants::asking());
    assert_eq!(user.web_need(&intent), WebNeed::Ready);
    assert!(get(&user, &url).await.unwrap().text.contains("docs page"));
    // A local address never asks (the run refuses it anyway).
    let local_ip = format!("http://{}/", std::net::Ipv4Addr::new(10, 1, 2, 3));
    for u in [local_ip.as_str(), "http://localhost:9/"] {
        let i = tb.intent(&call("fetch", json!({ "url": u }))).unwrap();
        assert_eq!(tb.web_need(&i), WebNeed::Ready, "{u}");
    }
}

#[tokio::test]
async fn redirects_follow_the_hop_rule_and_every_hop_is_vetted() {
    let (_server, port) = redirects().await;
    let at = |p: &str| format!("http://site.test:{port}{p}");
    // Ask mode, `site.test` granted.
    let (_d, tb) = web_toolbox(&[], &[LOOP], &NAMES, WebGrants::asking());
    tb.fence().web().grant("site.test");
    // The same host, a trailing slash: followed.
    let out = get(&tb, &at("/docs")).await.unwrap();
    assert!(out.text.contains("docs page"));
    assert_eq!(out.redirects, [("site.test".to_string(), port)]);
    // Apex to `www.`: followed though `www.site.test` is not granted.
    let out = get(&tb, &at("/apex")).await.unwrap();
    assert!(out.text.contains("final page"), "{}", out.text);
    // To another host not granted: refused, named without its query.
    let r = get(&tb, &at("/away")).await;
    assert!(denied(&r, &format!("http://other.test:{port}/x")), "{r:?}");
    assert!(denied(&r, "not followed") && !denied(&r, "token"), "{r:?}");
    // Five hops are followed; a sixth is refused.
    assert!(
        get(&tb, &at("/r1"))
            .await
            .unwrap()
            .text
            .contains("end of chain")
    );
    let r = get(&tb, &at("/r0")).await;
    assert!(denied(&r, "more than 5 redirects"), "{r:?}");
    // A hop carrying credentials or a (percent-encoded) secret: refused.
    assert!(denied(&get(&tb, &at("/cred")).await, "user name"));
    assert!(denied(&get(&tb, &at("/sec")).await, "possible secret"));
    // Open web: another public host is followed (and recorded).
    let (_d, open) = web_toolbox(&[], &[LOOP], &NAMES, WebGrants::open());
    let out = get(&open, &at("/away")).await.unwrap();
    assert!(out.text.contains("other page"));
    assert_eq!(out.redirects, [("other.test".to_string(), port)]);
    // A hop to a private address is refused whatever the setting.
    let r = get(&open, &at("/inside")).await;
    assert!(denied(&r, "private"), "{r:?}");
    // Credentials in the first URL never leave either.
    let r = get(&open, &format!("http://u:p@site.test:{port}/docs/")).await;
    assert!(denied(&r, "user name"), "{r:?}");
}

#[test]
fn the_hop_rule_same_host_www_upgrade_and_downgrade() {
    use govrun_tools::tools::fetch::{hop_allowed, redirect_allowed};
    let limits = Limits::default();
    let ask = WebGrants::asking();
    assert!(hop_allowed("site.test", "site.test", &limits, &ask));
    assert!(hop_allowed("site.test", "www.site.test", &limits, &ask));
    assert!(hop_allowed("www.site.test", "site.test", &limits, &ask));
    assert!(!hop_allowed("site.test", "evil.test", &limits, &ask));
    assert!(hop_allowed(
        "site.test",
        "evil.test",
        &limits,
        &WebGrants::open()
    ));
    let u = |s: &str| reqwest::Url::parse(s).unwrap();
    assert!(redirect_allowed(
        &u("http://site.test/a"),
        &u("https://site.test/a")
    ));
    assert!(!redirect_allowed(
        &u("https://site.test/a"),
        &u("http://site.test/a")
    ));
}

fn searxng_tool(server: &MockServer) -> SearchTool {
    SearchTool::new(SearchSettings {
        provider: SearchProvider::Searxng,
        url: Some(server.uri()),
        key_env: None,
    })
}

fn search_toolbox(tool: SearchTool) -> (tempfile::TempDir, Toolbox) {
    let dir = tempfile::tempdir().unwrap();
    let (tb, _) = toolbox_with(dir.path(), Limits::default());
    (dir, tb.with_search(tool))
}

#[tokio::test]
async fn search_is_absent_until_added_and_searxng_results_are_parsed_and_clipped() {
    let (_d, plain) = toolbox(&[], 1 << 20);
    assert!(!plain.names().contains(&"search".to_string()));
    let server = MockServer::start().await;
    let long = "s".repeat(500);
    let results: Vec<serde_json::Value> = (0..12)
        .map(|i| {
            json!({"title": format!("T{i} <b>bold</b>"), "url": format!("https://r{i}.example/"), "content": long, "extra": 1})
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "rust traits"))
        .and(query_param("format", "json"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "results": results, "unknown": true })),
        )
        .mount(&server)
        .await;
    let (_d, tb) = search_toolbox(searxng_tool(&server));
    assert!(tb.names().contains(&"search".to_string()));
    let c = call("search", json!({"query": "rust traits", "count": 50}));
    let intent = tb.intent(&c).unwrap();
    assert_eq!(intent.kind, govrun_tools::ToolKind::Search);
    assert_eq!(intent.network.as_deref(), Some("127.0.0.1"));
    let out = tb.run(&c).await.unwrap();
    // Clamped to 10, titles cleaned, snippets clipped to 300 characters.
    assert!(out.text.contains("10 results"), "{}", out.text);
    assert!(out.text.contains("10. T9 bold"), "{}", out.text);
    assert!(!out.text.contains("11. "));
    assert!(out.text.contains(&format!("{}…", "s".repeat(299))));
    assert!(!out.text.contains(&"s".repeat(300)));
    assert!(out.summary.contains("10 results"), "{}", out.summary);
    let out = tb
        .run(&call("search", json!({"query": "rust traits", "count": 0})))
        .await
        .unwrap();
    assert!(out.text.contains("1 results"), "{}", out.text);
    let out = tb
        .run(&call("search", json!({"query": "rust traits"})))
        .await
        .unwrap();
    assert!(out.text.contains("5 results"), "{}", out.text);
}

#[tokio::test]
async fn malformed_answers_are_tool_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "notjson"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>nope</html>"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "wrongshape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": "x"})))
        .mount(&server)
        .await;
    let (_d, tb) = search_toolbox(searxng_tool(&server));
    for q in ["notjson", "wrongshape"] {
        let r = tb.run(&call("search", json!({ "query": q }))).await;
        assert!(matches!(r, Err(ToolError::Http(_))), "{q}: {r:?}");
    }
}

#[tokio::test]
async fn brave_sends_the_key_in_a_header_only_and_a_missing_key_names_the_variable() {
    const VAR: &str = "GOVRUN_TEST_BRAVE_KEY_7F3";
    const KEY: &str = "brv-test-key-0123456789";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/res/v1/web/search"))
        .and(query_param("q", "tokio"))
        .and(query_param("count", "2"))
        .and(header("X-Subscription-Token", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "web": {"results": [
                {"title": "Tokio", "url": "https://tokio.rs/", "description": "An <strong>async</strong> runtime"},
                {"title": "Docs", "url": "https://docs.rs/tokio", "description": "API"}
            ]}
        })))
        .mount(&server)
        .await;
    let tool = SearchTool::new(SearchSettings {
        provider: SearchProvider::Brave,
        url: None,
        key_env: Some(VAR.into()),
    })
    .with_bases(vec![format!("{}/res/v1/web/search", server.uri())]);
    let (_d, tb) = search_toolbox(tool);
    let c = call("search", json!({"query": "tokio", "count": 2}));
    let r = tb.run(&c).await;
    assert!(
        matches!(&r, Err(ToolError::Unavailable(m)) if m.contains(VAR)),
        "{r:?}"
    );
    // SAFETY: a variable only this test reads.
    unsafe { std::env::set_var(VAR, KEY) };
    let out = tb.run(&c).await.unwrap();
    assert!(
        out.text
            .contains("1. Tokio\n   https://tokio.rs/\n   An async runtime"),
        "{}",
        out.text
    );
    assert!(!out.text.contains(KEY) && !out.summary.contains(KEY));
    let intent = tb.intent(&c).unwrap();
    assert!(!intent.summary.contains(KEY));
    // The key never travels in the URL.
    for req in server.received_requests().await.unwrap() {
        assert!(!req.url.as_str().contains(KEY));
    }
    unsafe { std::env::remove_var(VAR) };
}

#[tokio::test]
async fn keyless_merges_both_sources_drops_repeats_and_survives_one_failing() {
    use govrun_tools::tools::search::{merge, parse_results};
    let ddg = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("format", "json"))
        .and(query_param("no_html", "1"))
        .and(query_param("skip_disambig", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Heading": "Rust",
            "AbstractText": "Rust is a language.",
            "AbstractURL": "https://en.wikipedia.org/wiki/Rust",
            "RelatedTopics": [
                {"Text": "Cargo - the package manager", "FirstURL": "https://duckduckgo.com/Cargo"},
                {"Name": "Group", "Topics": [{"Text": "nested", "FirstURL": "https://duckduckgo.com/n"}]}
            ]
        })))
        .mount(&ddg)
        .await;
    let wiki = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .and(query_param("list", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "query": {"search": [
                {"title": "Rust (language)", "pageid": 42, "snippet": "<span class=\"searchmatch\">Rust</span> &quot;safe&quot;"},
                {"title": "Abstract again", "pageid": 7, "snippet": "x"}
            ]}
        })))
        .mount(&wiki)
        .await;
    let keyless = |bases: Vec<String>| {
        SearchTool::new(SearchSettings {
            provider: SearchProvider::Keyless,
            url: None,
            key_env: None,
        })
        .with_bases(bases)
    };
    let wiki_base = format!("{}/w/api.php", wiki.uri());
    let (_d, tb) = search_toolbox(keyless(vec![format!("{}/", ddg.uri()), wiki_base.clone()]));
    let out = tb
        .run(&call("search", json!({"query": "rust"})))
        .await
        .unwrap();
    let t = &out.text;
    assert!(
        t.contains("1. Rust\n   https://en.wikipedia.org/wiki/Rust"),
        "{t}"
    );
    assert!(
        t.contains("2. Cargo\n   https://duckduckgo.com/Cargo"),
        "{t}"
    );
    assert!(!t.contains("nested"), "{t}");
    assert!(
        t.contains(&format!(
            "3. Rust (language)\n   {}/?curid=42\n   Rust \"safe\"",
            wiki.uri()
        )),
        "{t}"
    );
    assert!(t.contains("4 results"), "{t}");
    // Keyless says so first; not when a search MCP server is on.
    assert!(
        t.starts_with(&format!(
            "{}\nsearch · keyless",
            govrun_core::config::KEYLESS_SEARCH_LINE
        )),
        "{t}"
    );
    let (_d, tb) = search_toolbox(
        keyless(vec![format!("{}/", ddg.uri()), wiki_base.clone()]).without_keyless_note(),
    );
    let out = tb
        .run(&call("search", json!({"query": "rust"})))
        .await
        .unwrap();
    assert!(out.text.starts_with("search · keyless"), "{}", out.text);
    // A repeat by URL is dropped.
    let a = parse_results(
        &json!({"results": [{"title": "a", "url": "https://x.example/", "content": ""}]}),
        "t",
    )
    .unwrap();
    let b = parse_results(
        &json!({"results": [{"title": "b", "url": "https://X.example", "content": ""}]}),
        "t",
    )
    .unwrap();
    assert_eq!(merge(vec![a, b], 5).len(), 1);
    // One source down: the other still answers; both down: an error.
    let down = |p: &str| format!("http://127.0.0.1:9{p}");
    let (_d, tb) = search_toolbox(keyless(vec![down("/"), wiki_base]));
    let out = tb
        .run(&call("search", json!({"query": "rust"})))
        .await
        .unwrap();
    assert!(out.text.contains("Rust (language)"), "{}", out.text);
    let (_d, tb) = search_toolbox(keyless(vec![down("/"), down("/w/api.php")]));
    let r = tb.run(&call("search", json!({"query": "rust"}))).await;
    assert!(
        matches!(&r, Err(ToolError::Http(m)) if m.contains("both sources failed")),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_private_address_is_reached_only_when_the_users_list_names_it() {
    use govrun_tools::tools::fetch::name_allowed;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("inside"))
        .mount(&server)
        .await;
    let port = server.address().port();
    let url = format!("http://127.0.0.1:{port}/");
    let web = WebGrants::asking();
    // The cloud metadata address, built so no scanner trips on it.
    let meta = std::net::Ipv4Addr::new(169, 254, 169, 254).to_string();
    let privates = [meta.as_str(), "127.0.0.1", "10.0.0.1", "fe80::1"];
    // The repository's list names metadata, loopback, private and
    // link-local addresses: never enough, and with the web open the
    // address check still refuses them.
    let repo_only = Limits {
        egress_allow: privates.iter().map(|s| s.to_string()).collect(),
        ..Limits::default()
    };
    for host in privates {
        assert!(!name_allowed(host, &repo_only, &web), "{host}");
    }
    let (_d, repo) = web_toolbox(&privates, &[], &[], WebGrants::open());
    let r = get(&repo, &url).await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))), "{r:?}");
    let r = get(&repo, &format!("http://{meta}/latest/")).await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))), "{r:?}");
    // An IPv6 link-local literal the repository names: refused.
    let v6 = std::net::Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
    let r = get(&repo, &format!("http://[{v6}]/")).await;
    assert!(matches!(r, Err(ToolError::EgressDenied(_))), "{r:?}");
    // A name that resolves (through the test resolver) to a private
    // address, with the repository naming both the name and the address:
    // refused, not asked, with the web open.
    let (_d, named) = web_toolbox(
        &["private.test", "127.0.0.2"],
        &[],
        &["private.test"],
        WebGrants::open(),
    );
    let r = get(&named, "http://private.test/").await;
    assert!(denied(&r, "private"), "{r:?}");
    // The user's own list names it: reached.
    let user = Limits {
        user_allow: vec![meta.clone()],
        ..Limits::default()
    };
    assert!(name_allowed(&meta, &user, &WebGrants::asking()));
    let (_d, mine) = web_toolbox(&[], &[LOOP], &[], WebGrants::asking());
    assert!(get(&mine, &url).await.unwrap().text.contains("inside"));
}
