//! Offline tests for the Ollama provider against a local wiremock server.

use std::time::Duration;

use govrun_provider::ollama::{assemble_ndjson, request_body, runtime_model, show};
use govrun_provider::{
    Block, Catalog, Message, OllamaConfig, OllamaProvider, Provider, ProviderError, Request,
    RetryPolicy, Role, ShowInfo, StopReason, StreamEvent, SystemBlock, ToolSpec, Usage, VecSink,
};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const STREAM: &str = r#"{"model":"qwen3:8b","message":{"role":"assistant","content":"Let me "},"done":false}
{"model":"qwen3:8b","message":{"role":"assistant","content":"look."},"done":false}
{"model":"qwen3:8b","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"read","arguments":{"path":"src/lib.rs"}}}]},"done":false}
{"model":"qwen3:8b","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":1234,"eval_count":56}
"#;

fn show_body(tools: bool) -> serde_json::Value {
    let caps = if tools {
        json!(["completion", "tools"])
    } else {
        json!(["completion"])
    };
    json!({
        "parameters": "stop \"<|im_end|>\"\ntemperature 0.6",
        "model_info": {"general.architecture": "qwen3", "qwen3.context_length": 40960},
        "capabilities": caps,
    })
}

fn cfg(server: &MockServer) -> OllamaConfig {
    OllamaConfig {
        base_url: server.uri(),
        num_ctx: None,
    }
}

fn request() -> Request {
    Request {
        system: vec![SystemBlock {
            text: "You are GovRun.".into(),
            cache: true,
            tail: false,
        }],
        messages: vec![
            Message::user_text("read it"),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolUse {
                    id: "call_0".into(),
                    name: "read".into(),
                    input: json!({"path": "a.rs"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    tool_use_id: "call_0".into(),
                    content: "fn a() {}".into(),
                    is_error: false,
                }],
            },
        ],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file.".into(),
            input_schema: json!({"type": "object"}),
            cache: true,
        }],
        max_output: 2048,
        effort: None,
        deadline: None,
    }
}

async fn mount_show(server: &MockServer, tools: bool) {
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(show_body(tools)))
        .mount(server)
        .await;
}

#[test]
fn ndjson_stream_assembles_text_tool_calls_and_usage() {
    let mut sink = VecSink::default();
    let r = assemble_ndjson(STREAM, &mut sink).unwrap();
    let Block::ToolUse { id, .. } = &r.blocks[1] else {
        panic!("{:?}", r.blocks)
    };
    let id = id.clone();
    assert!(id.starts_with("call_gr"), "{id}");
    assert_eq!(
        r.blocks,
        vec![
            Block::Text("Let me look.".into()),
            Block::ToolUse {
                id: id.clone(),
                name: "read".into(),
                input: json!({"path": "src/lib.rs"}),
            },
        ]
    );
    // Fallback ids never repeat across turns.
    let again = assemble_ndjson(STREAM, &mut VecSink::default()).unwrap();
    assert_ne!(again.blocks[1], r.blocks[1]);
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(
        r.usage,
        Usage {
            input: 1234,
            output: 56,
            cache_read: 0,
            cache_write: 0
        }
    );
    assert_eq!(r.model, "qwen3:8b");
    assert!(sink.0.contains(&StreamEvent::ToolUseStart {
        id: id.clone(),
        name: "read".into()
    }));
    assert_eq!(sink.0.last(), Some(&StreamEvent::Done(r.usage)));
}

#[test]
fn done_reasons_and_truncation() {
    let len = "{\"message\":{\"content\":\"x\"},\"done\":true,\"done_reason\":\"length\"}\n";
    assert_eq!(
        assemble_ndjson(len, &mut VecSink::default()).unwrap().stop,
        StopReason::MaxTokens
    );
    let cut = "{\"message\":{\"content\":\"x\"},\"done\":false}\n";
    assert!(assemble_ndjson(cut, &mut VecSink::default()).is_err());
    let err = "{\"error\":\"model crashed\"}\n";
    assert_eq!(
        assemble_ndjson(err, &mut VecSink::default()).unwrap_err(),
        ProviderError::BadRequest("model crashed".into())
    );
}

#[test]
fn request_maps_messages_tools_and_window() {
    let m = runtime_model("qwen3:8b", 40960, "http://h");
    let body = request_body(&m, &request(), true);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "You are GovRun."},
            {"role": "user", "content": "read it"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"function": {"name": "read", "arguments": {"path": "a.rs"}}}
            ]},
            {"role": "tool", "content": "fn a() {}", "tool_name": "read"}
        ])
    );
    assert_eq!(body["tools"][0]["function"]["name"], json!("read"));
    assert_eq!(
        body["options"],
        json!({"num_ctx": 40960, "num_predict": 2048})
    );
    assert_eq!(body["stream"], json!(true));
    let body = request_body(&m, &request(), false);
    assert!(body.get("tools").is_none());
}

#[test]
fn show_parsing_prefers_num_ctx() {
    let info = ShowInfo::parse(&show_body(true));
    assert_eq!(info.context_length, Some(40960));
    assert_eq!(info.num_ctx, None);
    assert!(info.tools);
    let with_ctx = json!({
        "parameters": "num_ctx 8192\nstop x",
        "model_info": {"general.architecture": "llama", "llama.context_length": 131072},
    });
    let info = ShowInfo::parse(&with_ctx);
    assert_eq!(info.window(), Some(8192));
    assert!(!info.tools);
}

#[tokio::test]
async fn show_window_beats_the_catalog() {
    let server = MockServer::start().await;
    mount_show(&server, true).await;
    let catalog = Catalog::bundled().with_override("qwen3:8b", 4096);
    let p = OllamaProvider::connect(cfg(&server), &catalog, "qwen3:8b")
        .await
        .unwrap();
    // Unset cap: the model's 40960, fitted to the 32K automatic cap.
    assert_eq!(
        p.model().context_window,
        govrun_provider::ollama::AUTO_NUM_CTX
    );
    assert!(p.supports_tools());
    assert!(p.note().is_none());
    let m = p.model();
    assert_eq!(
        (m.input_per_mtok, m.output_per_mtok, m.cache_read_per_mtok),
        (0.0, 0.0, 0.0)
    );
    // A configured cap still bounds it.
    let capped = OllamaConfig {
        num_ctx: Some(16384),
        ..cfg(&server)
    };
    let p = OllamaProvider::connect(capped, &catalog, "qwen3:8b")
        .await
        .unwrap();
    assert_eq!(p.model().context_window, 16384);
    // A cap above the model's length still stops at the length.
    let wide = OllamaConfig {
        num_ctx: Some(131_072),
        ..cfg(&server)
    };
    let p = OllamaProvider::connect(wide, &catalog, "qwen3:8b")
        .await
        .unwrap();
    assert_eq!(p.model().context_window, 40960);
}

#[tokio::test]
async fn no_tools_model_runs_text_only() {
    let server = MockServer::start().await;
    mount_show(&server, false).await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "{\"message\":{\"content\":\"hello\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":1}\n",
        ))
        .mount(&server)
        .await;
    let p = OllamaProvider::connect(cfg(&server), &Catalog::bundled(), "qwen3:8b")
        .await
        .unwrap();
    assert!(p.note().unwrap().contains("text-only"));
    let r = p
        .complete(&request(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.blocks, vec![Block::Text("hello".into())]);
    assert_eq!(r.stop, StopReason::EndTurn);
    let reqs = server.received_requests().await.unwrap();
    let chat = reqs.iter().find(|r| r.url.path() == "/api/chat").unwrap();
    let body: serde_json::Value = serde_json::from_slice(&chat.body).unwrap();
    assert!(body.get("tools").is_none());
}

#[tokio::test]
async fn full_stream_over_http() {
    let server = MockServer::start().await;
    mount_show(&server, true).await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_string(STREAM))
        .mount(&server)
        .await;
    let p = OllamaProvider::connect(cfg(&server), &Catalog::bundled(), "qwen3:8b")
        .await
        .unwrap();
    let r = p
        .complete(&request(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.usage.input, 1234);
    assert_eq!(r.usage.cost(p.model()).total(), 0);
}

#[tokio::test]
async fn missing_model_gets_the_pull_hint_without_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(404).set_body_string("{\"error\":\"model 'nope:1b' not found\"}"),
        )
        .mount(&server)
        .await;
    let e = show(&cfg(&server), "nope:1b").await.unwrap_err();
    assert!(matches!(&e, ProviderError::UnknownModel(m) if m.contains("ollama pull nope:1b")));
    let p = OllamaProvider::new(cfg(&server), runtime_model("nope:1b", 4096, "x"), true)
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 3,
            base: Duration::from_millis(1),
            max_wait: Duration::from_millis(2),
        });
    let e = p
        .complete(&request(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("ollama pull nope:1b"), "{e}");
    // One show plus one chat: the 404 was not retried.
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[test]
fn host_env_forms() {
    assert_eq!(
        OllamaConfig::from_vars(None).base_url,
        "http://127.0.0.1:11434"
    );
    assert_eq!(
        OllamaConfig::from_vars(Some("0.0.0.0:11500".into())).base_url,
        "http://0.0.0.0:11500"
    );
    assert_eq!(
        OllamaConfig::from_vars(Some("https://gpu.lan:443".into())).base_url,
        "https://gpu.lan:443"
    );
    assert_eq!(
        OllamaConfig::from_vars(Some("localhost".into())).base_url,
        "http://localhost:11434"
    );
}

#[tokio::test]
async fn reachability_probe() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version": "0.9.0"})))
        .mount(&server)
        .await;
    assert!(govrun_provider::ollama::reachable(&cfg(&server)).await);
    let dead = OllamaConfig {
        base_url: "http://127.0.0.1:9".into(),
        num_ctx: None,
    };
    assert!(!govrun_provider::ollama::reachable(&dead).await);
}

#[tokio::test]
async fn stalled_show_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(show_body(true))
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let e =
        govrun_provider::ollama::show_within(&cfg(&server), "qwen3:8b", Duration::from_millis(200))
            .await
            .unwrap_err();
    assert!(matches!(e, ProviderError::Transport(_)), "{e}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

// ---------------------------------------------------------------- effort

fn think(m: &govrun_provider::ModelInfo, level: govrun_provider::Effort) -> serde_json::Value {
    request_body(
        m,
        &Request {
            effort: Some(level),
            ..request()
        },
        true,
    )
    .get("think")
    .cloned()
    .unwrap_or(serde_json::Value::Null)
}

#[test]
fn thinking_families_send_think_with_max_clamped_to_high() {
    use govrun_provider::{Effort, EffortMap};
    for id in ["qwen3:8b", "deepseek-r1:14b"] {
        let m = runtime_model(id, 40960, "http://h");
        assert_eq!(m.effort, EffortMap::OllamaThink, "{id}");
        let got: Vec<_> = Effort::ALL.iter().map(|l| think(&m, *l)).collect();
        assert_eq!(
            got,
            [json!("low"), json!("medium"), json!("high"), json!("high")],
            "{id}"
        );
    }
}

#[test]
fn other_local_models_and_no_effort_send_no_think() {
    use govrun_provider::{Effort, EffortMap, ModelInfo};
    let m = runtime_model("llama3.2:latest", 8192, "http://h");
    assert_eq!(m.effort, EffortMap::None);
    for l in Effort::ALL {
        assert_eq!(think(&m, l), serde_json::Value::Null);
    }
    // A thinking model without a level: nothing.
    let q = runtime_model("qwen3:8b", 40960, "http://h");
    assert!(request_body(&q, &request(), true).get("think").is_none());
    // A mismatched map never leaks another wire's key into Ollama.
    let odd = ModelInfo {
        effort: EffortMap::OllamaThink,
        ..runtime_model("llama3.2:latest", 8192, "http://h")
    };
    assert_eq!(think(&odd, Effort::High), serde_json::Value::Null);
    assert_eq!(odd.effort_param(Effort::High), None);
    // Another wire's map is dropped when the provider takes the model.
    let p = OllamaProvider::new(
        OllamaConfig::from_vars(None),
        ModelInfo {
            effort: EffortMap::KimiK3,
            ..q
        },
        true,
    )
    .unwrap();
    assert_eq!(p.model().effort, EffortMap::None);
    let body = request_body(
        p.model(),
        &Request {
            effort: Some(Effort::High),
            ..request()
        },
        true,
    );
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("think").is_none());
}

fn ollama_delta(
    m: &govrun_provider::ModelInfo,
    level: govrun_provider::Effort,
) -> serde_json::Map<String, serde_json::Value> {
    let base = request_body(m, &request(), true);
    let with = request_body(
        m,
        &Request {
            effort: Some(level),
            ..request()
        },
        true,
    );
    with.as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| base.get(k.as_str()) != Some(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[test]
fn ollama_effort_param_is_some_exactly_when_the_body_carries_it() {
    use govrun_provider::{Effort, EffortMap, ModelInfo, ProviderKind};
    let mut models: Vec<ModelInfo> = Catalog::bundled().iter().cloned().collect();
    for id in [
        "qwen3:8b",
        "qwen3",
        "deepseek-r1:7b",
        "llama3.2:latest",
        "gpt-oss:20b",
        "kimi-k3",
        "MiniMax-M3",
        "claude-opus-4-1",
    ] {
        models.push(ModelInfo::from_override(id, 8192));
        models.push(runtime_model(id, 8192, "http://h"));
    }
    // The think map on a model outside the thinking families.
    models.push(ModelInfo {
        effort: EffortMap::OllamaThink,
        ..runtime_model("llama3.2:latest", 8192, "http://h")
    });
    let mut sent = 0;
    for raw in models {
        let p = OllamaProvider::new(OllamaConfig::from_vars(None), raw, true).unwrap();
        let served = p.model();
        if served.effort.is_mapped() {
            assert_eq!(served.effort.wire(), Some(ProviderKind::Ollama));
        }
        for l in Effort::ALL {
            let delta = ollama_delta(served, l);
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

// A local model the catalog does not list.

fn coder_show() -> serde_json::Value {
    json!({
        "parameters": "num_predict 4096\ntemperature 0.2",
        "model_info": {"general.architecture": "qwen2", "qwen2.context_length": 32768},
        "capabilities": ["completion", "tools", "insert"],
    })
}

#[tokio::test]
async fn unknown_local_model_resolves_its_window_from_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(coder_show()))
        .expect(1)
        .mount(&server)
        .await;
    let c = OllamaConfig {
        base_url: server.uri(),
        num_ctx: Some(65_536),
    };
    let id = "qwen2.5-coder:7b";
    assert!(Catalog::bundled().get(id).is_none());
    let m = govrun_provider::ollama::resolve_local(&c, id)
        .await
        .unwrap();
    assert_eq!(m.context_window, 32_768);
    assert_eq!(m.max_output, 4096);
    assert_eq!(m.source_url, "ollama");
    assert!(m.is_local() && !m.is_override());
    assert_eq!(m.input_per_mtok + m.output_per_mtok, 0.0);
    assert!(
        !m.sends_effort(),
        "qwen2.5 is not a verified thinking family"
    );
    // Cached: the mock expects exactly one /api/show call.
    let again = govrun_provider::ollama::resolve_local(&c, id)
        .await
        .unwrap();
    assert_eq!(again, m);
    // The synchronous path, from inside a runtime, hits the same cache.
    let sync = Catalog::bundled().resolve_or_local(id, &c).unwrap();
    assert_eq!(sync, m);
}

#[tokio::test]
async fn window_falls_back_to_num_ctx_and_is_capped_like_connect() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "parameters": "num_ctx 131072",
            "model_info": {"general.architecture": "llama"},
        })))
        .mount(&server)
        .await;
    let m = govrun_provider::ollama::resolve_local(&cfg(&server), "mystery:1b")
        .await
        .unwrap();
    assert_eq!(
        m.context_window,
        govrun_provider::ollama::AUTO_NUM_CTX,
        "capped at the automatic window the provider sends"
    );
    assert_eq!(
        m.max_output,
        govrun_provider::ollama::LOCAL_DEFAULT_MAX_OUTPUT
    );
}

#[tokio::test]
async fn thinking_family_keeps_effort_only_when_the_server_agrees() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model_info": {"general.architecture": "qwen3", "qwen3.context_length": 40960},
            "capabilities": ["completion", "tools"],
        })))
        .mount(&server)
        .await;
    let c = cfg(&server);
    let no_think = govrun_provider::ollama::resolve_local(&c, "qwen3-coder:30b")
        .await
        .unwrap();
    assert!(
        !no_think.sends_effort(),
        "server lists no thinking capability"
    );
    let info = ShowInfo::parse(&json!({
        "model_info": {"qwen3.context_length": 40960},
        "capabilities": ["completion", "thinking"],
    }));
    let think = govrun_provider::ollama::local_model(&c, "qwen3:8b", &info).unwrap();
    assert!(think.sends_effort());
    let gpt_oss = govrun_provider::ollama::local_model(&c, "gpt-oss:20b", &info).unwrap();
    assert!(
        !gpt_oss.sends_effort(),
        "gpt-oss think support is unverified"
    );
}

#[tokio::test]
async fn unknown_local_model_with_the_server_down_names_url_and_model() {
    let dead = OllamaConfig {
        base_url: "http://127.0.0.1:9".into(),
        num_ctx: None,
    };
    let e = govrun_provider::ollama::resolve_local(&dead, "qwen2.5-coder:7b")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("http://127.0.0.1:9"), "{e}");
    assert!(e.contains("`qwen2.5-coder:7b`"), "{e}");
    assert!(e.contains("ollama pull qwen2.5-coder:7b"), "{e}");
    assert!(!e.contains("add it to the catalog"), "{e}");
    // A non-Ollama id stays an unknown catalog model.
    let other = Catalog::bundled()
        .resolve_or_local("mystery-model", &dead)
        .unwrap_err();
    assert!(matches!(other, ProviderError::UnknownModel(_)), "{other}");
}

#[tokio::test]
async fn unknown_local_model_not_installed_suggests_a_pull() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "model not found"})))
        .mount(&server)
        .await;
    let e = govrun_provider::ollama::resolve_local(&cfg(&server), "nope:1b")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains(&server.uri()), "{e}");
    assert!(e.contains("not installed"), "{e}");
    assert!(e.contains("ollama pull nope:1b"), "{e}");
}

#[tokio::test]
async fn listing_appends_installed_local_models() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{"name": "qwen2.5-coder:7b"}, {"name": "gone:1b"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .and(wiremock::matchers::body_json(
            json!({"model": "qwen2.5-coder:7b"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(coder_show()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .and(wiremock::matchers::body_json(json!({"model": "gone:1b"})))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let c = cfg(&server);
    let found = govrun_provider::ollama::installed(&c, Duration::from_secs(2)).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "qwen2.5-coder:7b");
    assert_eq!(found[0].context_window, 32_768);
    let bundled = Catalog::bundled();
    let listed = Catalog::bundled().with_installed(found);
    assert_eq!(listed.len(), bundled.len() + 1);
    let m = listed.get("qwen2.5-coder:7b").unwrap();
    assert_eq!(
        format!("{} ({})", m.source_url, m.source_date),
        "ollama (local)"
    );
    // The synchronous listing from a runtime, with a budget a loaded
    // machine meets (the real 50 ms probe is covered by the absent case).
    let sync = Catalog::bundled().with_installed(govrun_provider::ollama::installed_blocking(
        &c,
        Duration::from_secs(10),
    ));
    assert!(sync.get("qwen2.5-coder:7b").is_some_and(|m| m.is_local()));
}

#[tokio::test]
async fn listing_adds_nothing_and_stays_fast_when_ollama_is_absent() {
    let dead = OllamaConfig {
        base_url: "http://127.0.0.1:9".into(),
        num_ctx: None,
    };
    let started = std::time::Instant::now();
    let listed = Catalog::bundled().with_local_ollama(&dead);
    assert_eq!(listed.len(), Catalog::bundled().len());
    assert!(started.elapsed() < Duration::from_secs(5));

    // A server that stalls past the budget adds nothing either.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"models": [{"name": "slow:1b"}]}))
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let listed = Catalog::bundled().with_local_ollama(&cfg(&server));
    assert!(listed.get("slow:1b").is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
}

async fn show_server(body: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_modelfile_num_ctx_wins_like_it_does_on_the_wire() {
    let server = show_server(json!({
        "parameters": "num_ctx 4096",
        "model_info": {"general.architecture": "llama", "llama.context_length": 131072},
    }))
    .await;
    let c = cfg(&server);
    let m = govrun_provider::ollama::resolve_local(&c, "small-ctx:8b")
        .await
        .unwrap();
    assert_eq!(m.context_window, 4096);
    let info = govrun_provider::ollama::show(&c, "small-ctx:8b")
        .await
        .unwrap();
    assert_eq!(info.window(), Some(m.context_window));
}

#[tokio::test]
async fn tiny_or_zero_windows_are_ignored() {
    // A zero num_ctx falls through to the context length.
    let server = show_server(json!({
        "parameters": "num_ctx 0",
        "model_info": {"general.architecture": "llama", "llama.context_length": 8192},
    }))
    .await;
    let m = govrun_provider::ollama::resolve_local(&cfg(&server), "zero:1b")
        .await
        .unwrap();
    assert_eq!(m.context_window, 8192);
    // Both too small (0 and 100): the LocalModel error, never a window of 0.
    let server = show_server(json!({
        "parameters": "num_ctx 100",
        "model_info": {"general.architecture": "llama", "llama.context_length": 0},
    }))
    .await;
    let e = govrun_provider::ollama::resolve_local(&cfg(&server), "tiny:1b")
        .await
        .unwrap_err();
    assert!(matches!(e, ProviderError::LocalModel(_)), "{e}");
    assert!(e.to_string().contains("no usable context length"), "{e}");
    let info = ShowInfo::parse(&json!({"model_info": {"x.context_length": 100}}));
    assert_eq!(info.window(), None);
}

#[tokio::test]
async fn listing_drops_hostile_or_non_local_names() {
    let server = MockServer::start().await;
    let huge = format!("{}:1b", "a".repeat(1024 * 1024));
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [
                {"name": "evil\u{1b}[2J:1b"},
                {"name": huge},
                {"name": "no-tag-here"},
                {"name": "claude-x:1"},
                {"name": "fine:1b"},
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(coder_show()))
        .mount(&server)
        .await;
    let found = govrun_provider::ollama::installed(&cfg(&server), Duration::from_secs(2)).await;
    let ids: Vec<_> = found.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["fine:1b"]);
}

#[tokio::test]
async fn messages_never_show_url_credentials() {
    let dead = OllamaConfig {
        base_url: "http://bob:hunter2@127.0.0.1:9".into(),
        num_ctx: None,
    };
    let e = govrun_provider::ollama::resolve_local(&dead, "creds:1b")
        .await
        .unwrap_err()
        .to_string();
    assert!(!e.contains("hunter2") && !e.contains("bob"), "{e}");
    assert!(e.contains("127.0.0.1:9"), "{e}");
    let info = ShowInfo::parse(&json!({"model_info": {"x.context_length": 8192}}));
    let m = govrun_provider::ollama::local_model(&dead, "creds:1b", &info).unwrap();
    assert!(!m.note.unwrap().contains("hunter2"));
}

// ---- the window follows the model ----------------------------

#[tokio::test]
async fn the_server_reported_window_is_used() {
    let server = show_server(json!({
        "model_info": {"general.architecture": "llama", "llama.context_length": 16384},
        "capabilities": ["completion", "tools"],
    }))
    .await;
    let p = OllamaProvider::connect(cfg(&server), &Catalog::bundled(), "small:3b")
        .await
        .unwrap();
    assert_eq!(p.model().context_window, 16_384);
    let body = govrun_provider::ollama::request_body(p.model(), &request(), true);
    assert_eq!(body["options"]["num_ctx"], 16_384, "the wire follows");
}

#[tokio::test]
async fn the_user_config_num_ctx_wins_over_the_model() {
    let server = show_server(json!({
        "model_info": {"general.architecture": "llama", "llama.context_length": 131072},
    }))
    .await;
    let c = OllamaConfig {
        base_url: server.uri(),
        num_ctx: Some(65_536),
    };
    let p = OllamaProvider::connect(c, &Catalog::bundled(), "big:70b")
        .await
        .unwrap();
    assert_eq!(p.model().context_window, 65_536);
}

#[tokio::test]
async fn a_silent_server_keeps_the_default_window() {
    let server = show_server(json!({"model_info": {}})).await;
    let catalog = Catalog::bundled().with_override("quiet:1b", 100_000);
    let p = OllamaProvider::connect(cfg(&server), &catalog, "quiet:1b")
        .await
        .unwrap();
    assert_eq!(
        p.model().context_window,
        govrun_provider::ollama::DEFAULT_NUM_CTX
    );
}

#[test]
fn the_automatic_window_is_capped_at_32k() {
    use govrun_provider::ollama::fit_window;
    assert_eq!(fit_window(Some(262_144), None, None), 32_768);
    assert_eq!(fit_window(Some(4_096), None, None), 4_096);
    assert_eq!(fit_window(Some(262_144), Some(100_000), None), 100_000);
    assert_eq!(fit_window(None, None, None), 8_192);
}

#[tokio::test]
async fn the_parameter_count_is_remembered() {
    let server = show_server(json!({
        "details": {"parameter_size": "1.5B"},
        "model_info": {"general.architecture": "qwen2", "qwen2.context_length": 32768},
    }))
    .await;
    let c = cfg(&server);
    govrun_provider::ollama::resolve_local(&c, "tiny:1.5b")
        .await
        .unwrap();
    assert_eq!(
        govrun_provider::ollama::parameter_count(&c, "tiny:1.5b"),
        Some(1_500_000_000)
    );
    let info =
        ShowInfo::parse(&json!({"model_info": {"general.parameter_count": 7_615_616_512u64}}));
    assert_eq!(info.parameters, Some(7_615_616_512));
}

// ---- stream caps ---------------------------------------------------

#[test]
fn text_over_the_response_cap_is_refused() {
    let chunk = "B".repeat(1_000_000);
    let mut body = String::new();
    for _ in 0..9 {
        body += &format!(
            "{{\"model\":\"m\",\"message\":{{\"role\":\"assistant\",\"content\":\"{chunk}\"}},\"done\":false}}\n"
        );
    }
    body += "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n";
    let e = assemble_ndjson(&body, &mut govrun_provider::VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("text over"), "{e}");
}

#[test]
fn tool_arguments_over_the_cap_across_lines_are_refused() {
    let chunk = "A".repeat(1_000_000);
    let mut body = String::new();
    for _ in 0..9 {
        body += &format!(
            "{{\"model\":\"m\",\"message\":{{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{{\"function\":{{\"name\":\"read\",\"arguments\":{{\"path\":\"{chunk}\"}}}}}}]}},\"done\":false}}\n"
        );
    }
    body += "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n";
    let e = assemble_ndjson(&body, &mut govrun_provider::VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("tool arguments over"), "{e}");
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
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(429).set_body_string("{\"error\":\"busy\"}"))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_string(STREAM))
        .with_priority(2)
        .mount(&server)
        .await;
    let p = OllamaProvider::new(cfg(&server), runtime_model("qwen3:8b", 40960, "x"), true)
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 3,
            base: Duration::from_millis(1),
            max_wait: Duration::from_millis(2),
        });
    let mut sink = WaitSink::default();
    p.complete(&request(), &mut sink).await.unwrap();
    assert_eq!(sink.waits, vec![(1, 3), (2, 3)]);
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    // A server error is retried without the rate-limit line.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_string(STREAM))
        .with_priority(2)
        .mount(&server)
        .await;
    let p = OllamaProvider::new(cfg(&server), runtime_model("qwen3:8b", 40960, "x"), true)
        .unwrap()
        .with_retry(RetryPolicy {
            max_retries: 3,
            base: Duration::from_millis(1),
            max_wait: Duration::from_millis(2),
        });
    let mut sink = WaitSink::default();
    p.complete(&request(), &mut sink).await.unwrap();
    assert!(sink.waits.is_empty(), "{:?}", sink.waits);
}
