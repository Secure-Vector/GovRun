//! Offline tests for the OpenAI-compatible provider: HTTP goes to a local
//! wiremock server, streams come from fixtures.

use std::time::Duration;

use govrun_provider::openai::{assemble_sse, request_body, stop_reason};
use govrun_provider::{
    Block, Catalog, Message, ModelInfo, OpenAiConfig, OpenAiProvider, Provider, ProviderError,
    Request, RetryPolicy, Role, StopReason, StreamEvent, SystemBlock, ToolSpec, Usage, VecSink,
};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk-test-OPENAI-SECRET-0123456789";

/// Text, then one tool call whose arguments arrive over three chunks, then
/// the finish reason and a usage-only chunk.
const FIXTURE: &str = "data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Reading \"}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"the file.\"}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}]}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\": \"}}]}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"src/lib.rs\\\", \"}}]}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"end\\\": 40}\"}}]}}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}

data: {\"id\":\"c1\",\"model\":\"gpt-6-sol\",\"choices\":[],\"usage\":{\"prompt_tokens\":9000,\"completion_tokens\":57,\"total_tokens\":9057,\"prompt_tokens_details\":{\"cached_tokens\":8000}}}

data: [DONE]

";

/// A Chat Completions reasoning row (the GPT-5.4-and-later rows use the
/// Responses API, tested in `tests/responses.rs`).
fn model() -> ModelInfo {
    Catalog::bundled().get("gpt-5.2").unwrap().clone()
}

fn plain_model() -> ModelInfo {
    ModelInfo {
        id: "local-coder".into(),
        max_output: 4096,
        ..ModelInfo::from_override("local-coder", 32_768)
    }
}

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        max_retries: 2,
        base: Duration::from_millis(1),
        max_wait: Duration::from_millis(5),
    }
}

fn provider(server: &MockServer) -> OpenAiProvider {
    OpenAiProvider::new(OpenAiConfig::new(KEY).with_base_url(server.uri()), model())
        .unwrap()
        .with_retry(fast_retry())
}

fn sse(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

fn conversation() -> Request {
    Request {
        system: vec![
            SystemBlock {
                text: "You are GovRun.".into(),
                cache: true,
                tail: false,
            },
            SystemBlock {
                text: "Rules.".into(),
                cache: false,
                tail: false,
            },
        ],
        messages: vec![
            Message::user_text("read lib.rs"),
            Message {
                role: Role::Assistant,
                blocks: vec![
                    Block::Text("Reading.".into()),
                    Block::ToolUse {
                        id: "call_1".into(),
                        name: "read".into(),
                        input: json!({"path": "src/lib.rs"}),
                    },
                ],
            },
            Message {
                role: Role::User,
                blocks: vec![
                    Block::ToolResult {
                        tool_use_id: "call_1".into(),
                        content: "fn main() {}".into(),
                        is_error: false,
                    },
                    Block::Text("now summarise".into()),
                ],
            },
        ],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file.".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            cache: true,
        }],
        max_output: 1000,
        effort: None,
        deadline: None,
    }
}

#[test]
fn request_maps_system_tool_calls_results_and_tools() {
    let body = request_body(&plain_model(), &conversation());
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "You are GovRun.\n\nRules."},
            {"role": "user", "content": "read lib.rs"},
            {"role": "assistant", "content": "Reading.", "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "read", "arguments": "{\"path\":\"src/lib.rs\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "fn main() {}"},
            {"role": "user", "content": "now summarise"}
        ])
    );
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "function": {
            "name": "read", "description": "Read a file.",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
        }}])
    );
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
    assert_eq!(body["max_tokens"], json!(1000));
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("temperature").is_none());
    // No cache markers of any kind.
    assert!(!body.to_string().contains("cache"));
}

#[test]
fn reasoning_model_uses_max_completion_tokens() {
    let body = request_body(&model(), &conversation());
    assert_eq!(body["max_completion_tokens"], json!(1000));
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("temperature").is_none());
}

#[test]
fn error_tool_result_is_marked() {
    let mut req = conversation();
    req.messages[2].blocks[0] = Block::ToolResult {
        tool_use_id: "call_1".into(),
        content: "not found".into(),
        is_error: true,
    };
    let body = request_body(&plain_model(), &req);
    assert_eq!(body["messages"][3]["content"], json!("error: not found"));
}

#[test]
fn stream_assembles_text_and_tool_call_deltas() {
    let mut sink = VecSink::default();
    let r = assemble_sse(FIXTURE, &mut sink).unwrap();
    assert_eq!(
        r.blocks,
        vec![
            Block::Text("Reading the file.".into()),
            Block::ToolUse {
                id: "call_a".into(),
                name: "read".into(),
                input: json!({"path": "src/lib.rs", "end": 40}),
            },
        ]
    );
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(r.model, "gpt-6-sol");
    assert_eq!(
        r.usage,
        Usage {
            input: 1000,
            output: 57,
            cache_read: 8000,
            cache_write: 0
        }
    );
    let deltas: Vec<&str> = sink
        .0
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolUseInputDelta { partial_json, .. } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas.concat(), "{\"path\": \"src/lib.rs\", \"end\": 40}");
    assert_eq!(sink.0[0], StreamEvent::TextDelta("Reading ".into()));
    assert!(sink.0.contains(&StreamEvent::ToolUseStart {
        id: "call_a".into(),
        name: "read".into()
    }));
    let done = sink
        .0
        .iter()
        .filter(|e| **e == StreamEvent::BlockDone)
        .count();
    assert_eq!(done, 2);
    assert_eq!(sink.0.last(), Some(&StreamEvent::Done(r.usage)));
}

#[test]
fn two_parallel_tool_calls_by_index() {
    let body = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}},{\"index\":1,\"id\":\"b\",\"function\":{\"name\":\"glob\",\"arguments\":\"{\\\"pattern\\\":\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"\\\"*.rs\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let r = assemble_sse(body, &mut VecSink::default()).unwrap();
    assert_eq!(r.blocks.len(), 2);
    assert_eq!(
        r.blocks[1],
        Block::ToolUse {
            id: "b".into(),
            name: "glob".into(),
            input: json!({"pattern": "*.rs"})
        }
    );
    // No usage chunk: zero usage, not an error.
    assert_eq!(r.usage, Usage::default());
    assert!(!r.usage_reported);
}

#[test]
fn a_stream_with_a_usage_chunk_is_reported() {
    let r = assemble_sse(FIXTURE, &mut VecSink::default()).unwrap();
    assert!(r.usage_reported);
    assert!(r.usage.input > 0);
}

#[test]
fn stop_reasons_map() {
    assert_eq!(stop_reason("stop"), StopReason::EndTurn);
    assert_eq!(stop_reason("tool_calls"), StopReason::ToolUse);
    assert_eq!(stop_reason("length"), StopReason::MaxTokens);
    assert_eq!(stop_reason("content_filter"), StopReason::Refusal);
    assert_eq!(stop_reason("weird"), StopReason::Other("weird".into()));
}

#[test]
fn truncated_stream_is_an_error() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    assert!(assemble_sse(body, &mut VecSink::default()).is_err());
}

#[tokio::test]
async fn completes_over_http_with_bearer_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(sse(FIXTURE))
        .expect(1)
        .mount(&server)
        .await;
    let r = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(r.usage.cache_read, 8000);
}

#[tokio::test]
async fn retries_429_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse(FIXTURE))
        .mount(&server)
        .await;
    let r = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.model, "gpt-6-sol");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn auth_failure_is_not_retried_and_hides_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!(
            "{{\"error\":{{\"message\":\"Incorrect API key provided: {KEY}\"}}}}"
        )))
        .mount(&server)
        .await;
    let e = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert_eq!(e, ProviderError::Auth);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn error_text_never_carries_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_string(format!(
            "{{\"error\":{{\"message\":\"bad field near {KEY}\"}}}}"
        )))
        .mount(&server)
        .await;
    let e = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(matches!(e, ProviderError::BadRequest(_)));
    let shown = format!("{e} {e:?}");
    assert!(!shown.contains(KEY), "{shown}");
    assert!(shown.contains("[redacted]"), "{shown}");
}

#[test]
fn debug_hides_the_key() {
    let cfg = OpenAiConfig::new(KEY);
    assert!(!format!("{cfg:?}").contains(KEY));
    let p = OpenAiProvider::new(cfg, model()).unwrap();
    assert!(!format!("{p:?}").contains(KEY));
}

#[test]
fn config_from_vars() {
    assert_eq!(
        OpenAiConfig::from_vars(None, None, None).unwrap_err(),
        ProviderError::Auth
    );
    let c = OpenAiConfig::from_vars(Some(KEY.into()), None, Some("org-1".into())).unwrap();
    assert_eq!(c.base_url, "https://api.openai.com/v1");
    assert_eq!(c.org.as_deref(), Some("org-1"));
    // A compatible endpoint may run without a key.
    let c = OpenAiConfig::from_vars(None, Some("http://127.0.0.1:8000/v1".into()), None).unwrap();
    assert!(c.api_key.is_empty());
}

#[tokio::test]
async fn keyless_endpoint_sends_no_authorization() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse(FIXTURE))
        .mount(&server)
        .await;
    let cfg = OpenAiConfig::from_vars(None, Some(server.uri()), None).unwrap();
    OpenAiProvider::new(cfg, plain_model())
        .unwrap()
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
    let reqs = server.received_requests().await.unwrap();
    assert!(reqs[0].headers.get("authorization").is_none());
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["model"], json!("local-coder"));
}

#[test]
fn plain_http_only_to_loopback() {
    use govrun_provider::openai::check_base_url;
    assert!(check_base_url("https://api.example.com/v1").is_ok());
    assert!(check_base_url("http://127.0.0.1:8000/v1").is_ok());
    assert!(check_base_url("http://localhost:1234/v1").is_ok());
    assert!(check_base_url("http://[::1]:8000/v1").is_ok());
    assert!(check_base_url("http://gpu.lan:8000/v1").is_err());
    assert!(check_base_url("http://10.0.0.5/v1").is_err());
    assert!(check_base_url("ftp://x/v1").is_err());
    let e = OpenAiProvider::new(
        OpenAiConfig::new(KEY).with_base_url("http://bob:hunter2@gw.example/v1"),
        model(),
    )
    .unwrap_err();
    let shown = format!("{e} {e:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
}

#[test]
fn url_credentials_never_shown() {
    let cfg = OpenAiConfig::new(KEY).with_base_url("https://bob:hunter2@gw.example/v1");
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("hunter2") && !dbg.contains("bob:"), "{dbg}");
    assert!(dbg.contains("https://gw.example/v1"), "{dbg}");
}

#[tokio::test]
async fn transport_error_hides_url_credentials() {
    // Nothing listens on port 9; the error text names the URL.
    let cfg = OpenAiConfig::new(KEY).with_base_url("http://bob:hunter2@127.0.0.1:9/v1");
    let e = OpenAiProvider::new(cfg, model())
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 0,
            ..fast_retry()
        })
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    let shown = format!("{e} {e:?}");
    assert!(matches!(e, ProviderError::Transport(_)), "{shown}");
    assert!(
        !shown.contains("hunter2") && !shown.contains(KEY),
        "{shown}"
    );
}

fn call_chunk(call: serde_json::Value) -> String {
    format!(
        "data: {}\n\n",
        json!({"choices": [{"delta": {"tool_calls": [call]}}]})
    )
}

fn finish_chunk() -> String {
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n"
        .to_string()
}

#[test]
fn repeated_name_and_id_are_not_appended() {
    let body = [
        call_chunk(
            json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{\"p\":"}}),
        ),
        call_chunk(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "1}"}})),
        finish_chunk(),
    ]
    .concat();
    let r = assemble_sse(&body, &mut VecSink::default()).unwrap();
    assert_eq!(
        r.blocks,
        vec![Block::ToolUse {
            id: "a".into(),
            name: "read".into(),
            input: json!({"p": 1})
        }]
    );
}

#[test]
fn id_change_after_start_is_ignored() {
    let body = [
        call_chunk(
            json!({"index": 0, "id": "first", "function": {"name": "read", "arguments": "{}"}}),
        ),
        call_chunk(json!({"index": 0, "id": "second", "function": {"name": "glob"}})),
        finish_chunk(),
    ]
    .concat();
    let mut sink = VecSink::default();
    let r = assemble_sse(&body, &mut sink).unwrap();
    assert_eq!(
        r.blocks,
        vec![Block::ToolUse {
            id: "first".into(),
            name: "read".into(),
            input: json!({})
        }]
    );
}

#[test]
fn missing_index_continues_the_open_call() {
    let body = [
        call_chunk(
            json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "{\"p\":"}}),
        ),
        call_chunk(json!({"function": {"arguments": "2}"}})),
        finish_chunk(),
    ]
    .concat();
    let r = assemble_sse(&body, &mut VecSink::default()).unwrap();
    assert_eq!(r.blocks.len(), 1);
    assert_eq!(
        r.blocks[0],
        Block::ToolUse {
            id: "a".into(),
            name: "read".into(),
            input: json!({"p": 2})
        }
    );
    // No index and nothing open: a new call with a unique fallback id.
    let body = [
        call_chunk(json!({"function": {"name": "glob", "arguments": "{}"}})),
        finish_chunk(),
    ]
    .concat();
    let r1 = assemble_sse(&body, &mut VecSink::default()).unwrap();
    let r2 = assemble_sse(&body, &mut VecSink::default()).unwrap();
    assert_ne!(r1.blocks[0], r2.blocks[0]);
}

#[test]
fn tool_arguments_over_8_mib_error() {
    let piece = "x".repeat(300 * 1024);
    let mut body =
        call_chunk(json!({"index": 0, "id": "a", "function": {"name": "read", "arguments": "\""}}));
    for _ in 0..28 {
        body.push_str(&call_chunk(
            json!({"index": 0, "function": {"arguments": piece}}),
        ));
    }
    body.push_str(&finish_chunk());
    let e = assemble_sse(&body, &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("8 MiB"), "{e}");
}

#[tokio::test]
async fn oversized_or_endless_event_errors() {
    let server = MockServer::start().await;
    // 3 MiB with no blank line: never a complete event.
    Mock::given(method("POST"))
        .respond_with(sse(&format!("data: {}", "y".repeat(3 * 1024 * 1024))))
        .mount(&server)
        .await;
    let e = provider(&server)
        .with_retry(RetryPolicy {
            max_retries: 0,
            ..fast_retry()
        })
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("2 MiB"), "{e}");
}

#[test]
fn crlf_and_split_chunks_parse() {
    let crlf = FIXTURE.replace('\n', "\r\n");
    let r = assemble_sse(&crlf, &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::ToolUse);
    // Byte-by-byte feeding through the parser gives the same result.
    use govrun_provider::anthropic::SseParser;
    use govrun_provider::openai::ChatAssembler;
    let mut p = SseParser::default();
    let mut asm = ChatAssembler::default();
    let mut sink = VecSink::default();
    for b in FIXTURE.as_bytes() {
        for ev in p.push(std::slice::from_ref(b)) {
            asm.handle(&ev.data, &mut sink).unwrap();
        }
    }
    assert!(asm.is_done());
    let split = asm.finish("", &mut sink).unwrap();
    assert_eq!(split.blocks, r.blocks);
    assert_eq!(split.usage, r.usage);
}

#[test]
fn malformed_json_mid_stream_errors() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: {not json\n\n";
    assert!(assemble_sse(body, &mut VecSink::default()).is_err());
}

#[test]
fn in_stream_errors_map_by_type() {
    let e = |payload: &str| {
        assemble_sse(&format!("data: {payload}\n\n"), &mut VecSink::default()).unwrap_err()
    };
    assert!(matches!(
        e(r#"{"error":{"type":"rate_limit_exceeded","message":"slow down"}}"#),
        ProviderError::RateLimited { .. }
    ));
    assert_eq!(
        e(r#"{"error":{"type":"server_error","code":"overloaded","message":"busy"}}"#),
        ProviderError::Overloaded
    );
    assert_eq!(
        e(r#"{"error":{"message":"bad schema"}}"#),
        ProviderError::BadRequest("bad schema".into())
    );
}

#[tokio::test]
async fn org_header_is_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("openai-organization", "org-7"))
        .respond_with(sse(FIXTURE))
        .expect(1)
        .mount(&server)
        .await;
    let mut cfg = OpenAiConfig::new(KEY).with_base_url(server.uri());
    cfg.org = Some("org-7".into());
    OpenAiProvider::new(cfg, model())
        .unwrap()
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
}

// ---------------------------------------------------------------- effort

fn effort_body(m: &ModelInfo, level: govrun_provider::Effort) -> serde_json::Value {
    request_body(
        m,
        &Request {
            effort: Some(level),
            ..conversation()
        },
    )
}

const LEVELS: [govrun_provider::Effort; 4] = govrun_provider::Effort::ALL;

#[test]
fn openai_reasoning_sends_reasoning_effort_with_max_as_xhigh() {
    let cat = Catalog::bundled();
    for id in ["gpt-5.2", "gpt-5", "o3"] {
        let m = cat.get(id).unwrap();
        assert_eq!(m.effort, govrun_provider::EffortMap::OpenaiReasoning);
        let got: Vec<_> = LEVELS
            .iter()
            .map(|l| effort_body(m, *l)["reasoning_effort"].clone())
            .collect();
        assert_eq!(
            got,
            [json!("low"), json!("medium"), json!("high"), json!("xhigh")]
        );
        assert!(effort_body(m, LEVELS[3]).get("thinking").is_none());
    }
}

#[test]
fn kimi_k3_clamps_medium_up_to_high() {
    let m = ModelInfo::from_override("kimi-k3", 256_000);
    assert_eq!(m.effort, govrun_provider::EffortMap::KimiK3);
    let got: Vec<_> = LEVELS
        .iter()
        .map(|l| effort_body(&m, *l)["reasoning_effort"].clone())
        .collect();
    assert_eq!(
        got,
        [json!("low"), json!("high"), json!("high"), json!("max")]
    );
    // The prefix lookup happens once, when the override is made: an entry
    // whose map is `none` sends nothing whatever its id.
    let bare = ModelInfo {
        id: "kimi-k3-preview".into(),
        ..plain_model()
    };
    assert!(
        effort_body(&bare, LEVELS[1])
            .get("reasoning_effort")
            .is_none()
    );
    assert!(effort_body(&m, LEVELS[0]).get("thinking").is_none());
}

#[test]
fn minimax_m3_toggles_thinking_and_m2_sends_nothing() {
    let m = ModelInfo::from_override("MiniMax-M3", 1_000_000);
    assert_eq!(m.effort, govrun_provider::EffortMap::MinimaxToggle);
    let got: Vec<_> = LEVELS
        .iter()
        .map(|l| effort_body(&m, *l)["thinking"].clone())
        .collect();
    assert_eq!(
        got,
        [
            json!({"type": "disabled"}),
            json!({"type": "adaptive"}),
            json!({"type": "adaptive"}),
            json!({"type": "adaptive"}),
        ]
    );
    for l in LEVELS {
        assert!(effort_body(&m, l).get("reasoning_effort").is_none());
    }
    // Case-insensitive prefix.
    assert_eq!(
        ModelInfo::from_override("minimax-m3-mini", 1).effort,
        govrun_provider::EffortMap::MinimaxToggle
    );
    for id in ["MiniMax-M2.5", "MiniMax-M2", "mistral-large", "local-coder"] {
        let m = ModelInfo::from_override(id, 32_768);
        assert_eq!(m.effort, govrun_provider::EffortMap::None, "{id}");
        for l in LEVELS {
            let body = effort_body(&m, l);
            assert!(body.get("thinking").is_none(), "{id}");
            assert!(body.get("reasoning_effort").is_none(), "{id}");
        }
    }
}

#[test]
fn no_effort_sends_nothing_even_for_a_reasoning_model() {
    let body = request_body(&model(), &conversation());
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("thinking").is_none());
    // A non-reasoning entry never gets `reasoning_effort`.
    let plain = ModelInfo {
        effort: govrun_provider::EffortMap::OpenaiReasoning,
        reasoning: false,
        ..plain_model()
    };
    assert!(
        effort_body(&plain, LEVELS[2])
            .get("reasoning_effort")
            .is_none()
    );
}

/// The body with `level` minus the body without any level: exactly the
/// effort parameter, or empty.
fn effort_delta(
    m: &ModelInfo,
    level: govrun_provider::Effort,
) -> serde_json::Map<String, serde_json::Value> {
    let base = request_body(m, &conversation());
    let with = effort_body(m, level);
    with.as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| base.get(k.as_str()) != Some(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[test]
fn a_kimi_or_minimax_id_with_map_none_sends_nothing_and_an_override_maps() {
    for id in ["kimi-k3", "kimi-k3-0901", "MiniMax-M3", "minimax-m3-mini"] {
        // Catalog-style entry: the map says `none`, so nothing goes out.
        let entry = ModelInfo {
            id: id.into(),
            effort: govrun_provider::EffortMap::None,
            ..plain_model()
        };
        let p = OpenAiProvider::new(OpenAiConfig::new(KEY), entry.clone()).unwrap();
        for l in LEVELS {
            assert_eq!(entry.effort_param(l), None, "{id}");
            assert!(effort_delta(&entry, l).is_empty(), "{id} {l}");
            assert!(effort_delta(p.model(), l).is_empty(), "{id} {l}");
        }
        assert!(!entry.sends_effort(), "{id}");
        // A config override for the same id is looked up by prefix once.
        let over = ModelInfo::from_override(id, 128_000);
        assert!(over.effort.is_mapped(), "{id}");
        assert!(over.sends_effort(), "{id}");
        for l in LEVELS {
            let (k, v) = over.effort_param(l).unwrap();
            let delta = effort_delta(&over, l);
            assert_eq!(delta.len(), 1, "{id} {l}");
            assert_eq!(delta[k], v, "{id} {l}");
        }
    }
}

#[test]
fn openai_effort_param_is_some_exactly_when_the_body_carries_it() {
    let cat = Catalog::bundled();
    let mut models: Vec<ModelInfo> = cat.iter().cloned().collect();
    for id in [
        "kimi-k3",
        "kimi-k3-0901",
        "MiniMax-M3",
        "minimax-m3-mini",
        "MiniMax-M2.5",
        "qwen3:8b",
        "deepseek-r1:7b",
        "llama3.2:latest",
        "claude-opus-4-1",
        "gpt-7-preview",
    ] {
        models.push(ModelInfo::from_override(id, 32_768));
    }
    // A hand-built non-reasoning entry with the reasoning map.
    models.push(ModelInfo {
        effort: govrun_provider::EffortMap::OpenaiReasoning,
        reasoning: false,
        ..plain_model()
    });
    let mut sent = 0;
    for raw in models {
        let p = OpenAiProvider::new(OpenAiConfig::new(KEY), raw.clone()).unwrap();
        let served = p.model();
        // Only Chat Completions maps survive onto this wire.
        if served.effort.is_mapped() {
            assert_eq!(
                served.effort.wire(),
                Some(govrun_provider::ProviderKind::Openai)
            );
        }
        for l in LEVELS {
            let delta = effort_delta(served, l);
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
        .respond_with(ResponseTemplate::new(200))
        .mount(&second)
        .await;
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/chat/completions", second.uri())),
        )
        .mount(&first)
        .await;
    let mut sink = VecSink::default();
    let err = provider(&first)
        .complete(&conversation(), &mut sink)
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
}

/// An OpenAI-compatible provider from the catalog (DeepSeek) rides the
/// OpenAI transport to its own endpoint with its own key: here the
/// endpoint is a loopback fake, set the way the user config's
/// `[models."<id>"] base_url` sets it.
#[tokio::test]
async fn a_compatible_catalog_model_reaches_its_endpoint_with_its_own_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer sk-deepseek-test"))
        .respond_with(sse(FIXTURE))
        .expect(1)
        .mount(&server)
        .await;
    let base = format!("{}/v1", server.uri());
    let models = govrun_core::Config::from_toml_str(&format!(
        "[models.\"deepseek-v4-pro\"]\nbase_url = \"{base}\"\n"
    ))
    .unwrap()
    .models;
    let info = Catalog::bundled()
        .with_user_models(&models)
        .get("deepseek-v4-pro")
        .cloned()
        .unwrap();
    assert_eq!(info.compatible_endpoint(), Some(base.as_str()));
    let env = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "sk-deepseek-test".to_string());
    let cfg =
        OpenAiConfig::for_catalog_model(&info, &env, &govrun_provider::UserEgressAllow::none())
            .unwrap();
    let p = OpenAiProvider::new(cfg, info)
        .unwrap()
        .with_retry(fast_retry());
    let r = p
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.stop, StopReason::ToolUse);
    let sent: serde_json::Value =
        serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(sent["model"], "deepseek-v4-pro");
}

// ---- stream caps ---------------------------------------------------

#[test]
fn text_over_the_response_cap_is_refused() {
    let chunk = "B".repeat(1_000_000);
    let mut body = String::new();
    for _ in 0..9 {
        body += &format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{chunk}\"}}}}]}}\n\n"
        );
    }
    body += "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let e = assemble_sse(&body, &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("text over"), "{e}");
}

#[test]
fn tool_arguments_over_the_cap_across_calls_are_refused() {
    // Nine calls of 1 MB each: every one under any per-call cap, the
    // response far over the shared one.
    let chunk = "A".repeat(1_000_000);
    let mut body = String::new();
    for i in 0..9 {
        body += &format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":{i},\"id\":\"c{i}\",\"function\":{{\"name\":\"read\",\"arguments\":\"{chunk}\"}}}}]}}}}]}}\n\n"
        );
    }
    body += "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let e = assemble_sse(&body, &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("tool arguments over"), "{e}");
}

#[test]
fn stream_usage_flag_controls_stream_options() {
    let on = request_body(&plain_model(), &conversation());
    assert_eq!(on["stream_options"], json!({"include_usage": true}));
    let off = ModelInfo {
        stream_usage: false,
        ..plain_model()
    };
    let body = request_body(&off, &conversation());
    assert!(body.get("stream_options").is_none());
    assert_eq!(body["stream"], json!(true));
}

#[test]
fn a_stream_without_a_usage_chunk_still_completes() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let r = assemble_sse(body, &mut VecSink::default()).unwrap();
    assert_eq!(r.usage, Usage::default());
    assert!(!r.usage_reported);
}

#[test]
fn usage_reported_is_true_when_a_chunk_arrived() {
    let r = assemble_sse(FIXTURE, &mut VecSink::default()).unwrap();
    assert!(r.usage_reported);
    assert!(r.usage.input > 0);
}

#[test]
fn max_completion_tokens_flag_swaps_the_field() {
    let m = ModelInfo {
        max_completion_tokens: true,
        ..plain_model()
    };
    let body = request_body(&m, &conversation());
    assert_eq!(body["max_completion_tokens"], json!(1000));
    assert!(body.get("max_tokens").is_none());
}

#[test]
fn catalog_wiring_matches_the_providers_docs() {
    let c = Catalog::bundled();
    for m in c.iter().filter(|m| m.provider == "together") {
        assert_eq!(
            m.base_url.as_deref(),
            Some("https://api.together.ai/v1"),
            "{}",
            m.id
        );
    }
    for m in c.iter().filter(|m| m.provider == "cerebras") {
        assert!(!m.stream_usage, "{}", m.id);
    }
    for m in c.iter().filter(|m| m.provider != "cerebras") {
        assert!(m.stream_usage, "{}", m.id);
    }
    for m in c.iter().filter(|m| m.provider == "moonshot") {
        assert!(m.max_completion_tokens, "{}", m.id);
    }
    for m in c.iter().filter(|m| m.provider != "moonshot") {
        assert!(!m.max_completion_tokens, "{}", m.id);
    }
    assert!(c.get("mistral-large-4-0").is_some());
    assert!(c.get("mistral-medium-2604").is_some());
    assert!(c.get("mistral-large-4").is_none());
    assert!(c.get("mistral-medium-3-5").is_none());
    let q = c.get("qwen/qwen3.8-27b").unwrap();
    assert_eq!(q.max_output, 16384);
    assert!(
        q.display.as_deref().unwrap().contains("preview")
            || q.note
                .as_deref()
                .unwrap()
                .to_lowercase()
                .contains("preview")
    );
}

/// The key check asks `GET {base}/models` with the bearer key and never
/// posts a generation: 200 takes the key, 401 refuses it, a 403, a 5xx
/// or a 429 says nothing, a 404 means no model list to ask.
#[tokio::test]
async fn the_key_check_lists_models_and_reads_the_status() {
    use govrun_provider::KeyCheck;
    for (status, want) in [
        (200, KeyCheck::Ok),
        (401, KeyCheck::Rejected { status: 401 }),
        (
            403,
            KeyCheck::Unknown("the vendor does not let this key list models (403)".into()),
        ),
        (503, KeyCheck::Unknown("HTTP 503".into())),
        (429, KeyCheck::Unknown("rate limited (HTTP 429)".into())),
        (404, KeyCheck::Skipped),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let p = provider(&server);
        assert!(p.checks_key());
        assert_eq!(p.check_key().await, want, "HTTP {status}");
        let got = server.received_requests().await.unwrap();
        assert_eq!(got.len(), 1, "one request");
        assert_eq!(got[0].method.as_str(), "GET", "never a generation");
    }
}

/// A compatible endpoint with no key has nothing to check.
#[tokio::test]
async fn no_key_no_check() {
    let server = MockServer::start().await;
    let p = OpenAiProvider::new(
        OpenAiConfig::new("").with_base_url(server.uri()),
        plain_model(),
    )
    .unwrap();
    assert!(!p.checks_key());
    assert_eq!(p.check_key().await, govrun_provider::KeyCheck::Skipped);
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// An endpoint that never answers: the check gives up and says so, the
/// key never in the reason.
#[tokio::test]
async fn a_silent_endpoint_is_unknown_not_rejected() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let got = provider(&server).check_key().await;
    assert!(started.elapsed() < Duration::from_secs(10));
    match got {
        govrun_provider::KeyCheck::Unknown(why) => {
            assert!(why.contains("no answer"), "{why}");
            assert!(!why.contains(KEY));
        }
        other => panic!("{other:?}"),
    }
}

/// Records the rate-limit waits the provider announces.
#[derive(Default)]
struct WaitSink {
    waits: Vec<(u32, u32)>,
}

impl govrun_provider::StreamSink for WaitSink {
    fn event(&mut self, _e: govrun_provider::StreamEvent) {}
    fn retrying(&mut self, retry: u32, of: u32, _wait: std::time::Duration) {
        self.waits.push((retry, of));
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
        .respond_with(sse(FIXTURE))
        .with_priority(2)
        .mount(&server)
        .await;
    let mut sink = WaitSink::default();
    provider(&server)
        .complete(&conversation(), &mut sink)
        .await
        .unwrap();
    assert_eq!(sink.waits, vec![(1, 2), (2, 2)]);
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    // A server error is retried without the rate-limit line.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse(FIXTURE))
        .with_priority(2)
        .mount(&server)
        .await;
    let mut sink = WaitSink::default();
    provider(&server)
        .complete(&conversation(), &mut sink)
        .await
        .unwrap();
    assert!(sink.waits.is_empty(), "{:?}", sink.waits);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
