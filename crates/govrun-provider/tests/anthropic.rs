//! Offline tests for the Anthropic provider. No live API calls: HTTP goes to a
//! local wiremock server and streams come from fixtures.

use std::time::Duration;

use govrun_provider::anthropic::{assemble_sse, request_body};
use govrun_provider::{
    AnthropicConfig, AnthropicProvider, Block, Catalog, Message, Provider, ProviderError, Request,
    RetryPolicy, StopReason, StreamEvent, SystemBlock, ToolSpec, Usage, VecSink,
};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk-ant-test-SECRET-0123456789";

const FIXTURE: &str = "event: message_start
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":120,\"cache_creation_input_tokens\":2000,\"cache_read_input_tokens\":8000,\"output_tokens\":1}}}

event: ping
data: {\"type\":\"ping\"}

event: content_block_start
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Reading \"}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"the file.\"}}

event: content_block_stop
data: {\"type\":\"content_block_stop\",\"index\":0}

event: content_block_start
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\": \"}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"src/lib.rs\\\", \"}}

event: content_block_delta
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"limit\\\": 40}\"}}

event: content_block_stop
data: {\"type\":\"content_block_stop\",\"index\":1}

event: message_delta
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":57}}

event: message_stop
data: {\"type\":\"message_stop\"}

";

fn expected_usage() -> Usage {
    Usage {
        input: 120,
        output: 57,
        cache_read: 8000,
        cache_write: 2000,
    }
}

fn sample_request() -> Request {
    Request {
        system: vec![
            SystemBlock {
                text: "identity".into(),
                cache: true,
                tail: false,
            },
            SystemBlock {
                text: "brief".into(),
                cache: true,
                tail: false,
            },
            SystemBlock {
                text: "volatile".into(),
                cache: false,
                tail: false,
            },
        ],
        messages: vec![Message::user_text("hi")],
        tools: vec![
            ToolSpec {
                name: "read".into(),
                description: "read a file".into(),
                input_schema: json!({"type": "object"}),
                cache: true,
            },
            ToolSpec {
                name: "grep".into(),
                description: "search".into(),
                input_schema: json!({"type": "object"}),
                cache: true,
            },
        ],
        max_output: 4096,
        effort: None,
        deadline: None,
    }
}

fn provider(server: &MockServer) -> AnthropicProvider {
    let cfg = AnthropicConfig::new(KEY).with_base_url(server.uri());
    AnthropicProvider::from_catalog(cfg, &Catalog::bundled(), "claude-sonnet-5")
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 3,
            base: Duration::from_millis(1),
            max_wait: Duration::from_millis(20),
        })
}

#[test]
fn request_json_marks_cache_boundaries() {
    let cat = Catalog::bundled();
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &sample_request());
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["max_tokens"], json!(4096));
    let sys = body["system"].as_array().unwrap();
    // The last cached system block is the prefix boundary.
    assert!(sys[0].get("cache_control").is_none());
    assert_eq!(sys[1]["cache_control"], json!({"type": "ephemeral"}));
    assert!(sys[2].get("cache_control").is_none());
    let tools = body["tools"].as_array().unwrap();
    assert!(tools[0].get("cache_control").is_none());
    assert_eq!(tools[1]["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(
        body["messages"][0]["content"][0],
        json!({"type": "text", "text": "hi"})
    );
}

#[test]
fn request_without_cached_blocks_has_no_cache_control() {
    let mut req = sample_request();
    for s in &mut req.system {
        s.cache = false;
    }
    for t in &mut req.tools {
        t.cache = false;
    }
    let body = request_body(Catalog::bundled().get("claude-sonnet-5").unwrap(), &req);
    assert!(!body.to_string().contains("cache_control"));
}

#[test]
fn max_output_clamped_to_model_limit() {
    let mut req = sample_request();
    req.max_output = 10_000_000;
    let m = Catalog::bundled().get("claude-haiku-4-5").unwrap().clone();
    assert_eq!(request_body(&m, &req)["max_tokens"], json!(m.max_output));
}

#[test]
fn fixture_stream_assembles_response_and_events() {
    let mut sink = VecSink::default();
    let r = assemble_sse(FIXTURE.as_bytes(), "fallback", &mut sink).unwrap();
    assert_eq!(r.model, "claude-sonnet-5");
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(r.usage, expected_usage());
    assert_eq!(
        r.blocks,
        vec![
            Block::Text("Reading the file.".into()),
            Block::ToolUse {
                id: "toolu_1".into(),
                name: "read".into(),
                input: json!({"path": "src/lib.rs", "limit": 40}),
            },
        ]
    );
    let delta = |s: &str| StreamEvent::ToolUseInputDelta {
        id: "toolu_1".into(),
        partial_json: s.into(),
    };
    assert_eq!(
        sink.0,
        vec![
            StreamEvent::TextDelta("Reading ".into()),
            StreamEvent::TextDelta("the file.".into()),
            StreamEvent::BlockDone,
            StreamEvent::ToolUseStart {
                id: "toolu_1".into(),
                name: "read".into()
            },
            delta("{\"path\": "),
            delta("\"src/lib.rs\", "),
            delta("\"limit\": 40}"),
            StreamEvent::BlockDone,
            StreamEvent::Done(expected_usage()),
        ]
    );
}

#[test]
fn fixture_split_across_odd_chunks_is_identical() {
    use govrun_provider::anthropic::{Assembler, SseParser};
    let mut sse = SseParser::default();
    let mut asm = Assembler::default();
    let mut sink = VecSink::default();
    for chunk in FIXTURE.as_bytes().chunks(7) {
        for ev in sse.push(chunk) {
            asm.handle(&ev, &mut sink).unwrap();
        }
    }
    let r = asm.finish("x").unwrap();
    assert_eq!(r.usage, expected_usage());
    assert_eq!(r.blocks.len(), 2);
    assert_eq!(sink.0.len(), 9);
}

#[test]
fn truncated_stream_is_an_error() {
    let cut = &FIXTURE[..FIXTURE.find("event: message_stop").unwrap()];
    let err = assemble_sse(cut.as_bytes(), "x", &mut VecSink::default()).unwrap_err();
    assert!(matches!(err, ProviderError::Transport(_)));
}

#[test]
fn stream_error_event_maps_to_overloaded() {
    let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let err = assemble_sse(body.as_bytes(), "x", &mut VecSink::default()).unwrap_err();
    assert_eq!(err, ProviderError::Overloaded);
}

fn sse_ok() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(FIXTURE)
}

#[tokio::test]
async fn rate_limit_then_success_retries_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", KEY))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_ok())
        .with_priority(2)
        .mount(&server)
        .await;

    let mut sink = VecSink::default();
    let r = provider(&server)
        .complete(&sample_request(), &mut sink)
        .await
        .unwrap();
    assert_eq!(r.usage, expected_usage());
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    // No events leaked from the failed attempt.
    assert_eq!(sink.0.len(), 9);
}

/// Keeps the events and every rate-limit wait the provider announced.
#[derive(Default)]
struct WaitSink {
    events: Vec<StreamEvent>,
    waits: Vec<(u32, u32, Duration)>,
}

impl govrun_provider::StreamSink for WaitSink {
    fn event(&mut self, e: StreamEvent) {
        self.events.push(e);
    }
    fn retrying(&mut self, retry: u32, of: u32, wait: Duration) {
        self.waits.push((retry, of, wait));
    }
}

#[tokio::test]
async fn a_rate_limit_wait_is_announced_before_each_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_ok())
        .with_priority(2)
        .mount(&server)
        .await;
    let mut sink = WaitSink::default();
    provider(&server)
        .complete(&sample_request(), &mut sink)
        .await
        .unwrap();
    let waits: Vec<(u32, u32)> = sink.waits.iter().map(|w| (w.0, w.1)).collect();
    assert_eq!(waits, vec![(1, 3), (2, 3)]);
    // The announcement is no stream event: nothing extra reaches the text.
    assert_eq!(sink.events.len(), 9);
    // An overload is retried without the rate-limit line.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(529))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse_ok())
        .with_priority(2)
        .mount(&server)
        .await;
    let mut sink = WaitSink::default();
    provider(&server)
        .complete(&sample_request(), &mut sink)
        .await
        .unwrap();
    assert!(sink.waits.is_empty());
}

#[tokio::test]
async fn overloaded_then_success_retries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(529))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse_ok())
        .with_priority(2)
        .mount(&server)
        .await;
    provider(&server)
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn rate_limit_gives_up_after_three_retries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let err = provider(&server)
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::RateLimited { .. }));
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn unauthorized_fails_without_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!(
            "{{\"type\":\"error\",\"error\":{{\"type\":\"authentication_error\",\"message\":\"bad key {KEY}\"}}}}"
        )))
        .mount(&server)
        .await;
    let err = provider(&server)
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert_eq!(err, ProviderError::Auth);
    assert!(!err.to_string().contains(KEY));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn bad_request_is_not_retried_and_scrubs_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_string(format!(
            "{{\"type\":\"error\",\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"echo {KEY}\"}}}}"
        )))
        .mount(&server)
        .await;
    let err = provider(&server)
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    let text = format!("{err} {err:?}");
    assert!(matches!(err, ProviderError::BadRequest(_)));
    assert!(!text.contains(KEY), "{text}");
    assert!(text.contains("[redacted]"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn transport_error_retries_then_reports_without_key() {
    // Nothing listens on this port once the listener is dropped. (Not a
    // dropped MockServer: wiremock pools servers and would reuse the port.)
    let uri = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let cfg = AnthropicConfig::new(KEY).with_base_url(uri);
    let p = AnthropicProvider::from_catalog(cfg, &Catalog::bundled(), "claude-sonnet-5")
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 2,
            base: Duration::from_millis(1),
            max_wait: Duration::from_millis(5),
        });
    let err = p
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Transport(_)));
    assert!(!format!("{err} {err:?}").contains(KEY));
}

#[test]
fn key_absent_from_config_debug() {
    let cfg = AnthropicConfig::new(KEY);
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(KEY));
    assert!(dbg.contains("[redacted]"));
    let p = AnthropicProvider::from_catalog(cfg, &Catalog::bundled(), "claude-opus-5-5").unwrap();
    assert!(!format!("{p:?}").contains(KEY));
}

#[test]
fn config_from_vars() {
    assert_eq!(
        AnthropicConfig::from_vars(None, None).unwrap_err(),
        ProviderError::Auth
    );
    let c = AnthropicConfig::from_vars(Some(KEY.into()), None).unwrap();
    assert_eq!(c.base_url, "https://api.anthropic.com");
    let c =
        AnthropicConfig::from_vars(Some(KEY.into()), Some("http://127.0.0.1:9".into())).unwrap();
    assert_eq!(c.base_url, "http://127.0.0.1:9");
}

#[test]
fn unknown_model_rejected_unless_overridden() {
    let cfg = AnthropicConfig::new(KEY);
    let err = AnthropicProvider::from_catalog(cfg.clone(), &Catalog::bundled(), "claude-future-9")
        .unwrap_err();
    assert_eq!(err, ProviderError::UnknownModel("claude-future-9".into()));
    let cat = Catalog::bundled().with_override("claude-future-9", 400_000);
    let p = AnthropicProvider::from_catalog(cfg, &cat, "claude-future-9").unwrap();
    assert_eq!(p.model().context_window, 400_000);
}

#[test]
fn non_anthropic_model_rejected() {
    let err = AnthropicProvider::from_catalog(
        AnthropicConfig::new(KEY),
        &Catalog::bundled(),
        "gpt-6-sol",
    )
    .unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)));
}

// ------------------------------------------------------------ review fixes

#[test]
fn retry_after_parsing_never_panics() {
    use govrun_provider::anthropic::parse_retry_after;
    assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
    assert_eq!(parse_retry_after(" 0.5 "), Some(Duration::from_millis(500)));
    assert_eq!(parse_retry_after("NaN"), None);
    assert_eq!(parse_retry_after("inf"), None);
    assert_eq!(parse_retry_after("-3"), None);
    assert_eq!(parse_retry_after("1e300"), None);
    assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
}

#[tokio::test]
async fn huge_retry_after_falls_back_to_backoff() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1e300"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse_ok())
        .with_priority(2)
        .mount(&server)
        .await;
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        provider(&server).complete(&sample_request(), &mut VecSink::default()),
    )
    .await
    .expect("did not sleep on the header value");
    assert!(r.is_ok());
}

#[tokio::test]
async fn read_timeout_is_transport_and_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse_ok().set_delay(Duration::from_millis(500)))
        .mount(&server)
        .await;
    let err = provider(&server)
        .with_read_timeout(Duration::from_millis(50))
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Transport(_)), "{err:?}");
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn stream_error_event_text_is_scrubbed() {
    let server = MockServer::start().await;
    let body = format!(
        "event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"echo {KEY}\"}}}}\n\n"
    );
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    let err = provider(&server)
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::BadRequest(_)));
    assert!(!format!("{err} {err:?}").contains(KEY));
}

#[test]
fn sse_parser_handles_byte_at_a_time_and_crlf() {
    use govrun_provider::anthropic::SseParser;
    let crlf = FIXTURE.replace('\n', "\r\n");
    for text in [FIXTURE.to_string(), crlf] {
        let mut p = SseParser::default();
        let mut n = 0;
        for b in text.as_bytes() {
            n += p.push(std::slice::from_ref(b)).len();
        }
        n += p.finish().len();
        assert_eq!(n, 13);
    }
}

#[test]
fn stop_reasons_map_including_unknown() {
    assert_eq!(StopReason::from_api("refusal"), StopReason::Refusal);
    assert_eq!(StopReason::from_api("pause_turn"), StopReason::PauseTurn);
    assert_eq!(StopReason::from_api("end_turn"), StopReason::EndTurn);
    assert_eq!(
        StopReason::from_api("model_context_window_exceeded"),
        StopReason::Other("model_context_window_exceeded".into())
    );
    assert_eq!(
        serde_json::to_value(StopReason::PauseTurn).unwrap(),
        json!("pause_turn")
    );
    assert_eq!(
        serde_json::to_value(StopReason::Refusal).unwrap(),
        json!("refusal")
    );
    let body = FIXTURE.replace(
        "\"stop_reason\":\"tool_use\"",
        "\"stop_reason\":\"brand_new\"",
    );
    let r = assemble_sse(body.as_bytes(), "x", &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::Other("brand_new".into()));
}

#[test]
fn sse_parser_accepts_mixed_separators() {
    use govrun_provider::anthropic::SseParser;
    let text = "event: a\ndata: 1\n\r\nevent: b\r\ndata: 2\r\n\nevent: c\ndata: 3\n\n";
    let mut p = SseParser::default();
    let mut evs = Vec::new();
    for b in text.as_bytes() {
        evs.extend(p.push(std::slice::from_ref(b)));
    }
    let names: Vec<(String, String)> = evs.into_iter().map(|e| (e.event, e.data)).collect();
    assert_eq!(
        names,
        vec![
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2".to_string()),
            ("c".to_string(), "3".to_string())
        ]
    );
}

#[test]
fn four_breakpoints_sit_at_the_tools_l0_l1_and_the_final_block() {
    use govrun_provider::Role;
    let cat = Catalog::bundled();
    let req = Request {
        system: vec![
            SystemBlock {
                text: "identity".into(),
                cache: true,
                tail: false,
            },
            SystemBlock {
                text: "brief and guides".into(),
                cache: true,
                tail: false,
            },
            // L1, large enough for its own breakpoint.
            SystemBlock {
                text: "memory and repo map".into(),
                cache: true,
                tail: false,
            },
        ],
        messages: vec![
            Message::user_text("first task"),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolUse {
                    id: "t1".into(),
                    name: "read".into(),
                    input: json!({"path": "a"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "a".into(),
                    is_error: false,
                }],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("done with the first".into())],
            },
            Message::user_text("second task"),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolUse {
                    id: "t2".into(),
                    name: "read".into(),
                    input: json!({"path": "b"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    tool_use_id: "t2".into(),
                    content: "b".into(),
                    is_error: false,
                }],
            },
        ],
        ..sample_request()
    };
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &req);
    let marked = body.to_string().matches("cache_control").count();
    assert_eq!(marked, 4);
    let sys = body["system"].as_array().unwrap();
    assert!(sys[0].get("cache_control").is_none());
    assert!(sys[1].get("cache_control").is_some(), "end of L0");
    assert!(sys[2].get("cache_control").is_some(), "end of L1");
    assert!(body["tools"][1].get("cache_control").is_some());
    let msgs = body["messages"].as_array().unwrap();
    // The last block of the final message, and nothing else.
    assert!(msgs[6]["content"][0].get("cache_control").is_some());
    for (i, m) in msgs.iter().enumerate() {
        if i != 6 {
            assert!(!m.to_string().contains("cache_control"), "message {i}");
        }
    }

    // A trailing text block after the results (the notes) rides uncached:
    // the breakpoint stays on the last result.
    let mut noted = req.clone();
    noted.messages[6]
        .blocks
        .push(Block::Text("Your notes: ...".into()));
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &noted);
    assert_eq!(body.to_string().matches("cache_control").count(), 4);
    assert!(
        body["messages"][6]["content"][0]
            .get("cache_control")
            .is_some()
    );
    assert!(
        body["messages"][6]["content"][1]
            .get("cache_control")
            .is_none()
    );

    // A small L1 is sent uncached: its breakpoint is dropped.
    let mut small = req.clone();
    small.system[2].cache = false;
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &small);
    assert_eq!(body.to_string().matches("cache_control").count(), 3);
    assert!(body["system"][1].get("cache_control").is_some());
    assert!(body["system"][2].get("cache_control").is_none());

    // A single-message request has nothing earlier to reuse: no marker.
    let first = Request {
        messages: vec![Message::user_text("only")],
        ..req
    };
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &first);
    assert!(!body["messages"].to_string().contains("cache_control"));
}

// ---------------------------------------------------------------- effort

#[test]
fn effort_is_sent_as_output_config_for_every_level() {
    use govrun_provider::Effort;
    let cat = Catalog::bundled();
    for id in ["claude-fable-5-1", "claude-opus-5-5", "claude-sonnet-5"] {
        let m = cat.get(id).unwrap();
        for (level, word) in [
            (Effort::Low, "low"),
            (Effort::Medium, "medium"),
            (Effort::High, "high"),
            (Effort::Max, "max"),
        ] {
            let req = Request {
                effort: Some(level),
                ..sample_request()
            };
            let body = request_body(m, &req);
            assert_eq!(body["output_config"], json!({ "effort": word }), "{id}");
            assert!(body.get("thinking").is_none(), "{id}");
            assert!(body.get("reasoning_effort").is_none(), "{id}");
        }
    }
}

/// Claude Fable 5.2 rejects forced tool use, sampling parameters and a
/// thinking setting other than its always-on adaptive thinking: the body
/// carries tools without `tool_choice`, no sampling field and no
/// `thinking`, with effort in `output_config`.
#[test]
fn fable_5_2_body_sends_no_tool_choice_sampling_or_thinking() {
    use govrun_provider::Effort;
    let cat = Catalog::bundled();
    let m = cat.get("claude-fable-5-2").unwrap();
    assert_eq!(m.context_window, 1_000_000);
    assert_eq!(m.max_output, 128_000);
    for effort in [None, Some(Effort::Low), Some(Effort::Max)] {
        let req = Request {
            effort,
            ..sample_request()
        };
        let body = request_body(m, &req);
        assert_eq!(body["model"], "claude-fable-5-2");
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        for key in ["tool_choice", "temperature", "top_p", "top_k", "thinking"] {
            assert!(body.get(key).is_none(), "{key} with {effort:?}");
        }
        match effort {
            Some(_) => assert!(body["output_config"]["effort"].is_string()),
            None => assert!(body.get("output_config").is_none()),
        }
    }
}

#[test]
fn no_effort_or_an_unmapped_model_sends_nothing() {
    use govrun_provider::{Effort, ModelInfo};
    let cat = Catalog::bundled();
    let body = request_body(cat.get("claude-sonnet-5").unwrap(), &sample_request());
    assert!(body.get("output_config").is_none());
    // Haiku 4.5 has extended thinking only: the effort parameter is not
    // documented for it, so a level sends nothing.
    for id in ["claude-haiku-4-5", "claude-haiku-4-5-20251001"] {
        let req = Request {
            effort: Some(Effort::High),
            ..sample_request()
        };
        let body = request_body(cat.get(id).unwrap(), &req);
        assert!(body.get("output_config").is_none(), "{id}");
        assert!(body.get("thinking").is_none(), "{id}");
    }
    // A config override (legacy Claude model) maps nothing.
    let legacy = ModelInfo::from_override("claude-opus-4-1", 200_000);
    let req = Request {
        effort: Some(Effort::High),
        ..sample_request()
    };
    let body = request_body(&legacy, &req);
    assert!(body.get("output_config").is_none());
    assert!(body.get("thinking").is_none());
}

#[test]
fn cache_breakpoints_do_not_move_with_effort() {
    use govrun_provider::Effort;
    let cat = Catalog::bundled();
    let m = cat.get("claude-sonnet-5").unwrap();
    let plain = request_body(m, &sample_request());
    for level in Effort::ALL {
        let req = Request {
            effort: Some(level),
            ..sample_request()
        };
        let mut body = request_body(m, &req);
        for key in ["system", "tools", "messages"] {
            assert_eq!(body[key], plain[key], "{key} at {level}");
        }
        body.as_object_mut().unwrap().remove("output_config");
        assert_eq!(body, plain, "{level}");
    }
}

fn anthropic_delta(
    m: &govrun_provider::ModelInfo,
    level: govrun_provider::Effort,
) -> serde_json::Map<String, serde_json::Value> {
    let base = request_body(m, &sample_request());
    let with = request_body(
        m,
        &Request {
            effort: Some(level),
            ..sample_request()
        },
    );
    with.as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| base.get(k.as_str()) != Some(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[test]
fn anthropic_effort_param_is_some_exactly_when_the_body_carries_it() {
    use govrun_provider::{Effort, EffortMap, ModelInfo, ProviderKind};
    let mut models: Vec<ModelInfo> = Catalog::bundled()
        .iter()
        .filter(|m| m.api == ProviderKind::Anthropic)
        .cloned()
        .collect();
    models.push(ModelInfo::from_override("claude-opus-4-1", 200_000));
    models.push(ModelInfo::from_override("claude-future-9", 200_000));
    // Another wire's maps on a Claude entry.
    for map in [
        EffortMap::KimiK3,
        EffortMap::MinimaxToggle,
        EffortMap::OllamaThink,
    ] {
        models.push(ModelInfo {
            effort: map,
            ..ModelInfo::from_override("claude-future-9", 200_000)
        });
    }
    let mut sent = 0;
    for raw in models {
        let p = AnthropicProvider::new(AnthropicConfig::new(KEY), raw).unwrap();
        let served = p.model();
        if served.effort.is_mapped() {
            assert_eq!(served.effort.wire(), Some(ProviderKind::Anthropic));
        }
        for l in Effort::ALL {
            let delta = anthropic_delta(served, l);
            match served.effort_param(l) {
                Some((k, v)) => {
                    assert_eq!(delta.len(), 1, "{} {l}", served.id);
                    assert_eq!(delta[k], v, "{} {l}", served.id);
                    sent += 1;
                }
                None => assert!(delta.is_empty(), "{} {l}: {delta:?}", served.id),
            }
        }
    }
    assert!(sent > 0);
}

#[tokio::test]
async fn a_redirect_is_an_error_and_the_key_never_reaches_the_second_server() {
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse_ok())
        .mount(&second)
        .await;
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/messages", second.uri())),
        )
        .mount(&first)
        .await;
    let mut sink = VecSink::default();
    let err = provider(&first)
        .complete(&sample_request(), &mut sink)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("302"), "{err}");
    assert!(!err.to_string().contains(KEY), "{err}");
    let seen = second.received_requests().await.unwrap();
    assert!(
        seen.is_empty(),
        "the second server saw {} requests",
        seen.len()
    );
    assert!(
        seen.iter().all(|r| !r.headers.contains_key("x-api-key")),
        "the key reached the second server"
    );
}

// ---- ids, stream caps and the call deadline ----------------------

fn ev76(e: &str, d: &str) -> String {
    format!("event: {e}\ndata: {d}\n\n")
}

fn valid_tool_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[test]
fn tool_uses_without_an_id_or_with_a_repeated_id_get_unique_valid_ids() {
    let mut t = String::new();
    t += &ev76("message_start", r#"{"type":"message_start","message":{}}"#);
    t += &ev76(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use"}}"#,
    );
    t += &ev76(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":0}"#,
    );
    t += &ev76(
        "content_block_start",
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"dup","name":"read"}}"#,
    );
    t += &ev76(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":1}"#,
    );
    t += &ev76(
        "content_block_start",
        r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"dup","name":"bash"}}"#,
    );
    t += &ev76(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":2}"#,
    );
    t += &ev76("message_stop", r#"{"type":"message_stop"}"#);
    let r = assemble_sse(t.as_bytes(), "fb", &mut VecSink::default()).unwrap();
    let ids: Vec<String> = r
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|i| valid_tool_id(i)), "{ids:?}");
    assert_eq!(ids[1], "dup", "the first use of an id keeps it");
    assert_ne!(ids[1], ids[2], "{ids:?}");
    assert_ne!(ids[0], ids[2], "{ids:?}");
}

#[test]
fn twenty_megabytes_of_tool_arguments_are_refused() {
    let mut h = String::new();
    h += &ev76("message_start", r#"{"type":"message_start","message":{}}"#);
    h += &ev76(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"x","name":"read"}}"#,
    );
    let chunk = "A".repeat(1_000_000);
    for _ in 0..20 {
        h += &ev76(
            "content_block_delta",
            &format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":"{chunk}"}}}}"#
            ),
        );
    }
    h += &ev76(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":0}"#,
    );
    h += &ev76("message_stop", r#"{"type":"message_stop"}"#);
    let e = assemble_sse(h.as_bytes(), "fb", &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("tool arguments over"), "{e}");
}

#[test]
fn text_over_the_response_cap_is_refused() {
    let mut h = String::new();
    h += &ev76("message_start", r#"{"type":"message_start","message":{}}"#);
    h += &ev76(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    );
    let chunk = "B".repeat(1_000_000);
    for _ in 0..9 {
        h += &ev76(
            "content_block_delta",
            &format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{chunk}"}}}}"#
            ),
        );
    }
    h += &ev76(
        "content_block_stop",
        r#"{"type":"content_block_stop","index":0}"#,
    );
    h += &ev76("message_stop", r#"{"type":"message_stop"}"#);
    let e = assemble_sse(h.as_bytes(), "fb", &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("text over"), "{e}");
}

/// A server that answers 200 and then sends a ping every 50 ms, forever.
fn trickling_server() -> String {
    use std::io::Write;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut s) = conn else { return };
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
                if s.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let ping = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
                loop {
                    let chunk = format!("{:x}\r\n{ping}\r\n", ping.len());
                    if s.write_all(chunk.as_bytes()).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_stream_that_trickles_forever_hits_the_call_deadline() {
    let cfg = AnthropicConfig::new(KEY).with_base_url(trickling_server());
    let p = AnthropicProvider::from_catalog(cfg, &Catalog::bundled(), "claude-sonnet-5")
        .unwrap()
        .with_deadline(Duration::from_millis(400));
    let started = std::time::Instant::now();
    let err = p
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(err.to_string().contains("deadline"), "{err}");
    assert_eq!(govrun_provider::CALL_DEADLINE, Duration::from_secs(20 * 60));
}

/// A server that sends one SSE event every `every` ms: a message start,
/// `deltas` text deltas, then the end; or, with `deltas` = None, the start
/// and then nothing at all.
fn paced_server(every: u64, deltas: Option<usize>) -> String {
    use std::io::Write;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut s) = conn else { return };
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
                if s.write_all(head.as_bytes()).is_err() {
                    return;
                }
                let mut send = |ev: String| {
                    let chunk = format!("{:x}\r\n{ev}\r\n", ev.len());
                    s.write_all(chunk.as_bytes()).is_ok()
                };
                let mut events = vec![ev76(
                    "message_start",
                    r#"{"type":"message_start","message":{"model":"m","usage":{"input_tokens":3}}}"#,
                )];
                if let Some(n) = deltas {
                    events.push(ev76(
                        "content_block_start",
                        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                    ));
                    for _ in 0..n {
                        events.push(ev76(
                            "content_block_delta",
                            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ab"}}"#,
                        ));
                    }
                    events.push(ev76(
                        "content_block_stop",
                        r#"{"type":"content_block_stop","index":0}"#,
                    ));
                    events.push(ev76("message_stop", r#"{"type":"message_stop"}"#));
                }
                for ev in events {
                    if !send(ev) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(every));
                }
                if deltas.is_some() {
                    // The end of the body, as the API closes its stream.
                    let _ = s.write_all(b"0\r\n\r\n");
                    return;
                }
                // Then nothing: the connection stays open.
                std::thread::sleep(Duration::from_secs(30));
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_slow_steady_stream_outlives_the_idle_limit_and_a_stalled_one_does_not() {
    let provider = |url: String| {
        AnthropicProvider::from_catalog(
            AnthropicConfig::new(KEY).with_base_url(url),
            &Catalog::bundled(),
            "claude-sonnet-5",
        )
        .unwrap()
        .with_read_timeout(Duration::from_secs(2))
    };
    // About 3.5 s in all, an event every 100 ms: longer than the 2 s limit
    // overall, yet never near 2 s without one (20x slack for a slow host).
    let slow = provider(paced_server(100, Some(30)));
    let r = slow
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.blocks, vec![Block::Text("ab".repeat(30))]);
    let stalled = provider(paced_server(100, None));
    let e = stalled
        .complete(&sample_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no data"), "{e}");
}

#[test]
fn the_call_ceiling_scales_with_the_requested_output() {
    use govrun_provider::call_deadline;
    let min = Duration::from_secs(20 * 60);
    assert_eq!(call_deadline(None, 0), min);
    assert_eq!(call_deadline(None, 1_000), min);
    // 6k tokens at 2 tokens a second: 50 minutes.
    assert_eq!(call_deadline(None, 6_000), Duration::from_secs(3_000));
    assert_eq!(call_deadline(None, 128_000), Duration::from_secs(6 * 3600));
    // The configured ceiling wins.
    assert_eq!(
        call_deadline(Some(Duration::from_secs(90)), 128_000),
        Duration::from_secs(90)
    );
}

/// The key check asks `GET /v1/models` with `x-api-key` and
/// `anthropic-version`, never `/v1/messages`.
#[tokio::test]
async fn the_key_check_lists_models_with_the_key_header() {
    use govrun_provider::{KeyCheck, Provider};
    for (status, want) in [
        (200, KeyCheck::Ok),
        (401, KeyCheck::Rejected { status: 401 }),
        (500, KeyCheck::Unknown("HTTP 500".into())),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("x-api-key", KEY))
            .and(header("anthropic-version", "2023-06-01"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let p = provider(&server);
        assert!(p.checks_key());
        assert_eq!(p.check_key().await, want, "HTTP {status}");
        let got = server.received_requests().await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].url.path(), "/v1/models");
    }
}
