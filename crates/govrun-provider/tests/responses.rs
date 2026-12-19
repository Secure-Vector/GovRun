//! Offline tests for the OpenAI Responses API path: HTTP goes to a local
//! wiremock server, streams come from fixtures.

use std::sync::Arc;
use std::time::Duration;

use govrun_provider::responses::{
    MAX_REASONING_ITEM_BYTES, MAX_REASONING_RESPONSES, ReasoningTable, assemble_sse, request_body,
    responses_usage,
};
use govrun_provider::{
    Block, Catalog, Effort, EffortMap, Image, Message, ModelInfo, OpenAiConfig, OpenAiProvider,
    OpenaiWire, Provider, ProviderError, ProviderKind, Request, RetryPolicy, Role, StopReason,
    StreamEvent, SystemBlock, ToolSpec, Usage, VecSink,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk-test-OPENAI-SECRET-0123456789";

fn model() -> ModelInfo {
    Catalog::bundled().get("gpt-6-sol").unwrap().clone()
}

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        max_retries: 2,
        base: Duration::from_millis(1),
        max_wait: Duration::from_millis(5),
    }
}

fn provider(server: &MockServer) -> OpenAiProvider {
    OpenAiProvider::new(
        OpenAiConfig::new(KEY).with_base_url(format!("{}/v1", server.uri())),
        model(),
    )
    .unwrap()
    .with_retry(fast_retry())
}

fn sse(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// One SSE body from a list of event objects.
fn stream(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or("")))
        .collect()
}

fn image() -> Image {
    Image {
        media: govrun_provider::ImageMedia::Png,
        data: Arc::new(vec![137, 80, 78, 71]),
    }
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
                    Block::ToolUse {
                        id: "call_2".into(),
                        name: "read".into(),
                        input: json!({"path": "src/main.rs"}),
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
                    Block::ToolResult {
                        tool_use_id: "call_2".into(),
                        content: "no such file".into(),
                        is_error: true,
                    },
                    Block::Text("now summarise".into()),
                    Block::Image(image()),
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
        effort: Some(Effort::High),
        deadline: None,
    }
}

fn reasoning_item(id: &str) -> Value {
    json!({"type": "reasoning", "id": id, "summary": [], "encrypted_content": format!("enc-{id}")})
}

fn text_events(text: &str) -> Vec<Value> {
    vec![
        json!({"type": "response.created", "sequence_number": 0, "response": {"id": "resp_1", "status": "in_progress"}}),
        json!({"type": "response.in_progress", "sequence_number": 1, "response": {}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": []}}),
        json!({"type": "response.content_part.added", "output_index": 0, "item_id": "msg_1", "content_index": 0, "part": {"type": "output_text", "text": ""}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "item_id": "msg_1", "content_index": 0, "delta": &text[..3]}),
        json!({"type": "response.output_text.delta", "output_index": 0, "item_id": "msg_1", "content_index": 0, "delta": &text[3..]}),
        json!({"type": "response.output_text.done", "output_index": 0, "item_id": "msg_1", "content_index": 0, "text": text}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}),
    ]
}

fn usage_json() -> Value {
    json!({
        "input_tokens": 9000,
        "input_tokens_details": {"cached_tokens": 6000, "cache_write_tokens": 2000},
        "output_tokens": 300,
        "output_tokens_details": {"reasoning_tokens": 200},
        "total_tokens": 9300
    })
}

fn completed() -> Value {
    json!({"type": "response.completed", "response": {"id": "resp_1", "model": "gpt-6-sol", "status": "completed", "usage": usage_json(), "output": []}})
}

/// Reasoning, then calls `ids` (args over two deltas each), then the
/// `done` items, an `arguments.done`, and a `completed` whose output
/// repeats the calls.
fn call_events(ids: &[&str], reasoning: &[&str]) -> Vec<Value> {
    let mut ev = Vec::new();
    let mut out = 0u64;
    for r in reasoning {
        ev.push(json!({"type": "response.output_item.added", "output_index": out, "item": {"type": "reasoning", "id": r, "summary": []}}));
        ev.push(json!({"type": "response.reasoning_summary_text.delta", "output_index": out, "item_id": r, "delta": "thinking"}));
        ev.push(json!({"type": "response.output_item.done", "output_index": out, "item": reasoning_item(r)}));
        out += 1;
    }
    let mut output = Vec::new();
    for id in ids {
        let fc = format!("fc_{id}");
        ev.push(json!({"type": "response.output_item.added", "output_index": out, "item": {"type": "function_call", "id": fc, "call_id": id, "name": "read", "arguments": "", "status": "in_progress"}}));
        ev.push(json!({"type": "response.function_call_arguments.delta", "output_index": out, "item_id": fc, "delta": "{\"path\": "}));
        ev.push(json!({"type": "response.function_call_arguments.delta", "output_index": out, "item_id": fc, "delta": format!("\"{id}.rs\"}}")}));
        let args = format!("{{\"path\": \"{id}.rs\"}}");
        ev.push(json!({"type": "response.function_call_arguments.done", "output_index": out, "item_id": fc, "arguments": args}));
        let item = json!({"type": "function_call", "id": fc, "call_id": id, "name": "read", "arguments": args, "status": "completed"});
        ev.push(json!({"type": "response.output_item.done", "output_index": out, "item": item}));
        output.push(item);
        out += 1;
    }
    ev.push(json!({"type": "response.completed", "response": {"id": "resp_2", "model": "gpt-6-sol", "status": "completed", "usage": usage_json(), "output": output}}));
    ev
}

// ------------------------------------------------------------ request body

#[test]
fn request_body_has_exactly_the_documented_fields() {
    let body = request_body(&model(), &conversation(), &ReasoningTable::default());
    let keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut want = vec![
        "model",
        "instructions",
        "input",
        "tools",
        "tool_choice",
        "max_output_tokens",
        "reasoning",
        "stream",
        "store",
        "include",
    ];
    let mut got = keys.clone();
    want.sort_unstable();
    got.sort_unstable();
    assert_eq!(got, want);
    for forbidden in [
        "previous_response_id",
        "conversation",
        "background",
        "metadata",
        "user",
        "safety_identifier",
        "prompt_cache_retention",
        "prompt_cache_options",
        "temperature",
        "top_p",
        "parallel_tool_calls",
        "text",
        "messages",
    ] {
        assert!(body.get(forbidden).is_none(), "{forbidden}");
    }
    assert_eq!(body["model"], "gpt-6-sol");
    assert_eq!(body["instructions"], "You are GovRun.\n\nRules.");
    assert_eq!(body["store"], json!(false));
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["reasoning"], json!({"effort": "high"}));
    // Reasoning shares the output budget: never below 25,000.
    assert_eq!(body["max_output_tokens"], json!(25_000));
    assert_eq!(
        body["tools"],
        json!([{
            "type": "function",
            "name": "read",
            "description": "Read a file.",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
            "strict": false,
        }])
    );
    let input = body["input"].as_array().unwrap();
    assert_eq!(
        input[0],
        json!({"role": "user", "content": [{"type": "input_text", "text": "read lib.rs"}]})
    );
    assert_eq!(
        input[1],
        json!({"role": "assistant", "content": [{"type": "output_text", "text": "Reading."}]})
    );
    assert_eq!(
        input[2],
        json!({"type": "function_call", "call_id": "call_1", "name": "read", "arguments": "{\"path\":\"src/lib.rs\"}"})
    );
    assert!(input[2]["arguments"].is_string());
    assert_eq!(input[3]["call_id"], "call_2");
    assert_eq!(
        input[4],
        json!({"type": "function_call_output", "call_id": "call_1", "output": "fn main() {}"})
    );
    assert_eq!(
        input[5],
        json!({"type": "function_call_output", "call_id": "call_2", "output": "error: no such file"})
    );
    assert_eq!(input[6]["role"], "user");
    assert_eq!(
        input[6]["content"][0],
        json!({"type": "input_text", "text": "now summarise"})
    );
    assert_eq!(input[6]["content"][1]["type"], "input_image");
    assert_eq!(input.len(), 7);
    let text = body.to_string();
    assert!(!text.contains("fc_"), "{text}");
    assert!(!text.contains("\"id\""), "{text}");
}

#[test]
fn a_larger_output_is_kept_and_the_model_limit_still_caps() {
    let req = Request {
        max_output: 64_000,
        ..conversation()
    };
    let body = request_body(&model(), &req, &ReasoningTable::default());
    assert_eq!(body["max_output_tokens"], json!(64_000));
    let req = Request {
        max_output: 900_000,
        ..conversation()
    };
    let body = request_body(&model(), &req, &ReasoningTable::default());
    assert_eq!(body["max_output_tokens"], json!(128_000));
}

#[test]
fn effort_levels_map_and_max_follows_the_row() {
    let cat = Catalog::bundled();
    let body = |m: &ModelInfo, l: Effort| {
        request_body(
            m,
            &Request {
                effort: Some(l),
                ..conversation()
            },
            &ReasoningTable::default(),
        )["reasoning"]
            .clone()
    };
    let sol = cat.get("gpt-6-sol").unwrap();
    let got: Vec<Value> = Effort::ALL.iter().map(|l| body(sol, *l)).collect();
    assert_eq!(
        got,
        [
            json!({"effort": "low"}),
            json!({"effort": "medium"}),
            json!({"effort": "high"}),
            json!({"effort": "xhigh"})
        ]
    );
    let next = cat.get("gpt-6.1-sol").unwrap();
    assert_eq!(body(next, Effort::Max), json!({"effort": "max"}));
    assert_eq!(body(next, Effort::Low), json!({"effort": "low"}));
    let none = Request {
        effort: None,
        ..conversation()
    };
    assert!(
        request_body(sol, &none, &ReasoningTable::default())
            .get("reasoning")
            .is_none()
    );
}

// ------------------------------------------------- Chat Completions golden

/// The Chat Completions body for a compatible-vendor row and for older
/// OpenAI rows, byte for byte as before the Responses path existed.
#[test]
fn chat_completions_bodies_are_unchanged() {
    let cat = Catalog::bundled();
    let req = Request {
        effort: Some(Effort::Max),
        ..conversation()
    };
    for (id, want) in [
        ("deepseek-v4-pro", GOLDEN_DEEPSEEK),
        ("gpt-5.2", GOLDEN_GPT_5_2),
        ("gpt-4.1", GOLDEN_GPT_4_1),
    ] {
        let m = cat.get(id).unwrap();
        assert!(!m.uses_responses(), "{id}");
        let m = m.clone().on_wire(ProviderKind::Openai);
        let got = govrun_provider::openai::request_body(&m, &req).to_string();
        assert_eq!(got, want, "{id}");
    }
}

const GOLDEN_DEEPSEEK: &str = "{\"max_tokens\":1000,\"messages\":[{\"content\":\"You are GovRun.\\n\\nRules.\",\"role\":\"system\"},{\"content\":\"read lib.rs\",\"role\":\"user\"},{\"content\":\"Reading.\",\"role\":\"assistant\",\"tool_calls\":[{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_1\",\"type\":\"function\"},{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/main.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_2\",\"type\":\"function\"}]},{\"content\":\"fn main() {}\",\"role\":\"tool\",\"tool_call_id\":\"call_1\"},{\"content\":\"error: no such file\",\"role\":\"tool\",\"tool_call_id\":\"call_2\"},{\"content\":[{\"text\":\"now summarise\",\"type\":\"text\"},{\"image_url\":{\"url\":\"data:image/png;base64,iVBORw==\"},\"type\":\"image_url\"}],\"role\":\"user\"}],\"model\":\"deepseek-v4-pro\",\"stream\":true,\"stream_options\":{\"include_usage\":true},\"tool_choice\":\"auto\",\"tools\":[{\"function\":{\"description\":\"Read a file.\",\"name\":\"read\",\"parameters\":{\"properties\":{\"path\":{\"type\":\"string\"}},\"type\":\"object\"}},\"type\":\"function\"}]}";
const GOLDEN_GPT_5_2: &str = "{\"max_completion_tokens\":1000,\"messages\":[{\"content\":\"You are GovRun.\\n\\nRules.\",\"role\":\"system\"},{\"content\":\"read lib.rs\",\"role\":\"user\"},{\"content\":\"Reading.\",\"role\":\"assistant\",\"tool_calls\":[{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_1\",\"type\":\"function\"},{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/main.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_2\",\"type\":\"function\"}]},{\"content\":\"fn main() {}\",\"role\":\"tool\",\"tool_call_id\":\"call_1\"},{\"content\":\"error: no such file\",\"role\":\"tool\",\"tool_call_id\":\"call_2\"},{\"content\":[{\"text\":\"now summarise\",\"type\":\"text\"},{\"image_url\":{\"url\":\"data:image/png;base64,iVBORw==\"},\"type\":\"image_url\"}],\"role\":\"user\"}],\"model\":\"gpt-5.2\",\"reasoning_effort\":\"xhigh\",\"stream\":true,\"stream_options\":{\"include_usage\":true},\"tool_choice\":\"auto\",\"tools\":[{\"function\":{\"description\":\"Read a file.\",\"name\":\"read\",\"parameters\":{\"properties\":{\"path\":{\"type\":\"string\"}},\"type\":\"object\"}},\"type\":\"function\"}]}";
const GOLDEN_GPT_4_1: &str = "{\"max_tokens\":1000,\"messages\":[{\"content\":\"You are GovRun.\\n\\nRules.\",\"role\":\"system\"},{\"content\":\"read lib.rs\",\"role\":\"user\"},{\"content\":\"Reading.\",\"role\":\"assistant\",\"tool_calls\":[{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_1\",\"type\":\"function\"},{\"function\":{\"arguments\":\"{\\\"path\\\":\\\"src/main.rs\\\"}\",\"name\":\"read\"},\"id\":\"call_2\",\"type\":\"function\"}]},{\"content\":\"fn main() {}\",\"role\":\"tool\",\"tool_call_id\":\"call_1\"},{\"content\":\"error: no such file\",\"role\":\"tool\",\"tool_call_id\":\"call_2\"},{\"content\":[{\"text\":\"now summarise\",\"type\":\"text\"},{\"image_url\":{\"url\":\"data:image/png;base64,iVBORw==\"},\"type\":\"image_url\"}],\"role\":\"user\"}],\"model\":\"gpt-4.1\",\"stream\":true,\"stream_options\":{\"include_usage\":true},\"tool_choice\":\"auto\",\"tools\":[{\"function\":{\"description\":\"Read a file.\",\"name\":\"read\",\"parameters\":{\"properties\":{\"path\":{\"type\":\"string\"}},\"type\":\"object\"}},\"type\":\"function\"}]}";

// ---------------------------------------------------------------- catalog

fn row(extra: &str) -> String {
    format!(
        "[[model]]\nid = \"x-model\"\ncontext_window = 1000\nmax_output = 100\ninput_per_mtok = 1.0\noutput_per_mtok = 1.0\ncache_read_per_mtok = 0.0\ncache_write_per_mtok = 0.0\nsource_url = \"u\"\nsource_date = \"2026-11-11\"\n{extra}\n"
    )
}

#[test]
fn the_wire_field_is_only_for_openai_rows_at_the_default_endpoint() {
    let ok = row(
        "provider = \"openai\"\napi = \"openai\"\nwire = \"responses\"\neffort = \"openai-responses\"",
    );
    let c = Catalog::parse(&ok).unwrap();
    assert!(c.get("x-model").unwrap().uses_responses());
    for bad in [
        // A compatible vendor.
        "provider = \"deepseek\"\napi = \"openai\"\nbase_url = \"https://api.deepseek.com/v1\"\nkey_env = \"DEEPSEEK_API_KEY\"\nwire = \"responses\"",
        // An OpenAI row with its own endpoint.
        "provider = \"openai\"\napi = \"openai\"\nbase_url = \"https://proxy.example.com/v1\"\nwire = \"responses\"",
        // A Bedrock row.
        "provider = \"openai\"\napi = \"bedrock\"\nauth = \"aws\"\nwire = \"responses\"",
        // Another wire.
        "provider = \"anthropic\"\napi = \"anthropic\"\nwire = \"responses\"",
    ] {
        let e = Catalog::parse(&row(bad)).unwrap_err();
        assert!(e.contains("wire = \"responses\""), "{e}");
    }
    let e = Catalog::parse(&row(
        "provider = \"openai\"\napi = \"openai\"\nreasoning = true\neffort = \"openai-responses\"",
    ))
    .unwrap_err();
    assert!(e.contains("needs wire"), "{e}");
    let e = Catalog::parse(&row(
        "provider = \"openai\"\napi = \"openai\"\nreasoning = true\neffort = \"openai-reasoning\"\neffort_max = \"max\"",
    ))
    .unwrap_err();
    assert!(e.contains("effort_max"), "{e}");
    let chat = Catalog::parse(&row("provider = \"openai\"\napi = \"openai\"")).unwrap();
    assert_eq!(chat.get("x-model").unwrap().wire, OpenaiWire::Chat);
}

#[test]
fn on_wire_clears_the_field_off_openai_and_keeps_the_map_on_it() {
    let m = model();
    assert_eq!(m.effort, EffortMap::OpenaiResponses);
    let served = m.clone().on_wire(ProviderKind::Openai);
    assert!(served.uses_responses());
    assert_eq!(served.effort, EffortMap::OpenaiResponses);
    assert_eq!(
        served.effort_param(Effort::Low),
        Some(("reasoning", json!({"effort": "low"})))
    );
    for other in [
        ProviderKind::Bedrock,
        ProviderKind::Anthropic,
        ProviderKind::Ollama,
    ] {
        let off = m.clone().on_wire(other);
        assert_eq!(off.wire, OpenaiWire::Chat, "{other:?}");
        assert!(!off.uses_responses());
        assert_eq!(off.effort, EffortMap::None);
        assert!(off.effort_max.is_none());
    }
    let p = OpenAiProvider::new(OpenAiConfig::new(KEY), model()).unwrap();
    assert!(p.model().uses_responses());
    assert_eq!(p.model().effort, EffortMap::OpenaiResponses);
}

#[test]
fn bundled_responses_rows_are_openai_rows_with_a_passed_smoke() {
    let cat = Catalog::bundled();
    let mut n = 0;
    let mut pending = Vec::new();
    for m in cat.iter().filter(|m| m.uses_responses()) {
        n += 1;
        assert_eq!(m.provider, "openai", "{}", m.id);
        assert!(m.base_url.is_none(), "{}", m.id);
        if m.tool_use_untested() {
            pending.push(m.id.as_str());
        }
        assert_eq!(m.effort, EffortMap::OpenaiResponses, "{}", m.id);
    }
    assert_eq!(n, 14);
    // Added after the live smoke of 12 November 2026: marked until they run.
    pending.sort_unstable();
    assert_eq!(pending, ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.3-astra"]);
    for id in ["gpt-5.4-mini", "gpt-5.4-nano", "gpt-5.2", "gpt-4.1"] {
        assert!(!cat.get(id).unwrap().uses_responses(), "{id}");
    }
}

// ----------------------------------------------------------------- stream

#[test]
fn text_stream_assembles() {
    let mut ev = text_events("Hello there.");
    ev.push(completed());
    let mut sink = VecSink::default();
    let (r, reasoning) = assemble_sse(&stream(&ev), &mut sink).unwrap();
    assert_eq!(r.blocks, vec![Block::Text("Hello there.".into())]);
    assert_eq!(r.stop, StopReason::EndTurn);
    assert_eq!(r.model, "gpt-6-sol");
    assert!(r.usage_reported);
    assert!(reasoning.is_empty());
    let deltas: Vec<_> = sink
        .0
        .iter()
        .filter_map(|e| match e {
            StreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["Hel", "lo there."]);
    assert!(matches!(sink.0.last(), Some(StreamEvent::Done(_))));
}

#[test]
fn one_call_gives_one_tool_use() {
    let mut sink = VecSink::default();
    let (r, reasoning) =
        assemble_sse(&stream(&call_events(&["call_a"], &["rs_1"])), &mut sink).unwrap();
    assert_eq!(
        r.blocks,
        vec![Block::ToolUse {
            id: "call_a".into(),
            name: "read".into(),
            input: json!({"path": "call_a.rs"}),
        }]
    );
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(reasoning, vec![reasoning_item("rs_1")]);
    assert!(sink.0.iter().any(|e| matches!(e,
        StreamEvent::ToolUseStart { id, name } if id == "call_a" && name == "read")));
    let args: String = sink
        .0
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolUseInputDelta { partial_json, .. } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(args, "{\"path\": \"call_a.rs\"}");
}

#[test]
fn two_parallel_calls_each_give_exactly_one_tool_use() {
    let (r, _) = assemble_sse(
        &stream(&call_events(&["call_a", "call_b"], &[])),
        &mut VecSink::default(),
    )
    .unwrap();
    let ids: Vec<_> = r
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::ToolUse { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["call_a", "call_b"]);
}

#[test]
fn unparseable_arguments_are_kept_as_text() {
    let ev = vec![
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_x", "name": "read", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 0, "item_id": "fc_1", "delta": "{\"path\": "}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_x", "name": "read", "arguments": "{\"path\": "}}),
        completed(),
    ];
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert!(
        matches!(&r.blocks[0], Block::ToolUse { input: Value::String(s), .. } if s == "{\"path\": ")
    );
}

#[test]
fn tool_arguments_over_8_mib_across_items_error() {
    let big = "x".repeat(1024 * 1024);
    let mut ev = Vec::new();
    for i in 0..9u64 {
        ev.push(json!({"type": "response.output_item.added", "output_index": i, "item": {"type": "function_call", "id": format!("fc_{i}"), "call_id": format!("c{i}"), "name": "read", "arguments": ""}}));
        ev.push(json!({"type": "response.function_call_arguments.delta", "output_index": i, "item_id": format!("fc_{i}"), "delta": big}));
    }
    ev.push(completed());
    let e = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("8 MiB"), "{e}");
}

#[test]
fn refusal_text_is_visible_text() {
    let ev = vec![
        json!({"type": "response.refusal.delta", "output_index": 0, "item_id": "msg_1", "content_index": 0, "delta": "I can't help with that."}),
        completed(),
    ];
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert_eq!(
        r.blocks,
        vec![Block::Text("I can't help with that.".into())]
    );
    assert_eq!(r.stop, StopReason::EndTurn);
}

fn incomplete(reason: &str) -> Value {
    json!({"type": "response.incomplete", "response": {"status": "incomplete", "incomplete_details": {"reason": reason}, "usage": usage_json()}})
}

#[test]
fn incomplete_at_max_output_tokens() {
    let mut ev = text_events("Partial answer");
    ev.push(incomplete("max_output_tokens"));
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::MaxTokens);
    // With nothing written it is an error, never an empty success.
    let e = assemble_sse(
        &stream(&[incomplete("max_output_tokens")]),
        &mut VecSink::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&e, ProviderError::BadRequest(m) if m.contains("max_output_tokens")),
        "{e}"
    );
}

#[test]
fn incomplete_by_content_filter_is_a_refusal_not_max_tokens() {
    let mut ev = text_events("Some text");
    ev.push(incomplete("content_filter"));
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::Refusal);
    let e = assemble_sse(
        &stream(&[incomplete("content_filter")]),
        &mut VecSink::default(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("content filter"), "{e}");
    let e = assemble_sse(
        &stream(&[incomplete("max_messages")]),
        &mut VecSink::default(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("max_messages"), "{e}");
}

#[test]
fn failed_and_error_events_map_by_code() {
    let failed = |code: &str| {
        let ev = json!({"type": "response.failed", "response": {"status": "failed", "error": {"code": code, "message": "went wrong"}}});
        assemble_sse(&stream(&[ev]), &mut VecSink::default()).unwrap_err()
    };
    assert!(matches!(
        failed("rate_limit_exceeded"),
        ProviderError::RateLimited { .. }
    ));
    assert!(matches!(
        failed("server_error"),
        ProviderError::Transport(_)
    ));
    let e = failed("invalid_prompt");
    assert!(
        matches!(&e, ProviderError::BadRequest(m) if m == "invalid_prompt: went wrong"),
        "{e}"
    );

    let mut ev = text_events("Hello there.");
    ev.push(json!({"type": "error", "code": "server_error", "message": "upstream hiccup", "param": null, "sequence_number": 9}));
    let e = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap_err();
    assert!(
        matches!(&e, ProviderError::Transport(m) if m.contains("upstream hiccup")),
        "{e}"
    );
    // An event without a message never shows the raw event.
    let ev = json!({"type": "error", "code": "bad_thing", "secret_field": "RAW"});
    let e = assemble_sse(&stream(&[ev]), &mut VecSink::default()).unwrap_err();
    assert!(!e.to_string().contains("RAW"), "{e}");
}

#[test]
fn a_truncated_stream_is_an_error() {
    let e = assemble_sse(
        &stream(&text_events("Hello there.")),
        &mut VecSink::default(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("response.completed"), "{e}");
    // A call never finished in a completed response is a broken stream.
    let mut ev = call_events(&["call_a"], &[]);
    ev.retain(|e| e["type"] != "response.output_item.done");
    let e = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("output_item.done"), "{e}");
}

#[test]
fn null_usage_is_reported_as_unknown() {
    let mut ev = text_events("Hello there.");
    ev.push(
        json!({"type": "response.completed", "response": {"status": "completed", "usage": null}}),
    );
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert!(!r.usage_reported);
    assert_eq!(r.usage, Usage::default());
}

#[test]
fn unknown_event_types_are_ignored() {
    let mut ev = vec![
        json!({"type": "response.queued"}),
        json!({"type": "response.reasoning_text.delta", "delta": "x"}),
        json!({"type": "response.compaction.started"}),
        json!({"type": "response.something_new", "data": 1}),
    ];
    ev.extend(text_events("Hello there."));
    ev.push(completed());
    let (r, _) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert_eq!(r.blocks, vec![Block::Text("Hello there.".into())]);
}

// ------------------------------------------------------------------ usage

#[test]
fn usage_takes_cache_reads_and_writes_out_of_input() {
    let u = responses_usage(&usage_json());
    assert_eq!(
        u,
        Usage {
            input: 1000,
            output: 300,
            cache_read: 6000,
            cache_write: 2000,
        }
    );
    // Absent cache_write is 0; nonsense never underflows.
    let u = responses_usage(
        &json!({"input_tokens": 10, "input_tokens_details": {"cached_tokens": 50}, "output_tokens": 1}),
    );
    assert_eq!(u.input, 0);
    assert_eq!(u.cache_write, 0);
    // Cost on a GPT-5.6 row: $5 in, $0.50 cached, $6.25 write, $30 out.
    let m = Catalog::bundled().get("gpt-5.6-sol").unwrap().clone();
    let c = responses_usage(&usage_json()).cost(&m);
    assert_eq!(c.input, 5000);
    assert_eq!(c.cache_read, 3000);
    assert_eq!(c.cache_write, 12_500);
    assert_eq!(c.output, 9000);
}

// -------------------------------------------------------- reasoning table

fn assistant_calls(ids: &[&str]) -> Request {
    let calls = ids
        .iter()
        .map(|id| Block::ToolUse {
            id: (*id).into(),
            name: "read".into(),
            input: json!({}),
        })
        .collect();
    Request {
        messages: vec![
            Message::user_text("go"),
            Message {
                role: Role::Assistant,
                blocks: calls,
            },
        ],
        ..conversation()
    }
}

fn types(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            i["type"]
                .as_str()
                .or_else(|| i["role"].as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

#[test]
fn stored_reasoning_goes_back_only_for_the_exact_calls() {
    let t = ReasoningTable::default();
    t.store(
        vec!["a".into(), "b".into()],
        vec![reasoning_item("rs_1"), reasoning_item("rs_2")],
    );
    let body = request_body(&model(), &assistant_calls(&["a", "b"]), &t);
    assert_eq!(
        types(&body),
        [
            "user",
            "reasoning",
            "reasoning",
            "function_call",
            "function_call"
        ]
    );
    assert_eq!(body["input"][1], reasoning_item("rs_1"));
    assert_eq!(body["input"][2], reasoning_item("rs_2"));
    for ids in [&["a", "c"][..], &["b", "a"], &["a"], &["a", "b", "c"]] {
        let body = request_body(&model(), &assistant_calls(ids), &t);
        assert!(!types(&body).contains(&"reasoning".to_string()), "{ids:?}");
    }
}

#[test]
fn table_caps_drop_and_evict() {
    let t = ReasoningTable::default();
    let huge =
        json!({"type": "reasoning", "encrypted_content": "x".repeat(MAX_REASONING_ITEM_BYTES)});
    t.store(vec!["a".into()], vec![huge]);
    assert!(t.is_empty());
    // Five items of 250 KiB exceed the 1 MiB per-response cap.
    let item = json!({"type": "reasoning", "encrypted_content": "y".repeat(250 * 1024)});
    t.store(vec!["a".into()], vec![item.clone(); 5]);
    assert!(t.is_empty());
    for i in 0..=MAX_REASONING_RESPONSES {
        t.store(vec![format!("c{i}")], vec![reasoning_item("rs")]);
    }
    assert_eq!(t.len(), MAX_REASONING_RESPONSES);
    assert!(t.lookup(&["c0"]).is_none());
    assert!(t.lookup(&["c1"]).is_some());
    // The 4 MiB total evicts the oldest.
    let t = ReasoningTable::default();
    for i in 0..20 {
        t.store(vec![format!("d{i}")], vec![item.clone(); 3]);
    }
    assert!(t.bytes() <= 4 * 1024 * 1024);
    assert!(t.lookup(&["d0"]).is_none());
    assert!(t.lookup(&["d19"]).is_some());
    // A response without calls stores nothing.
    let t = ReasoningTable::default();
    t.store(Vec::new(), vec![reasoning_item("rs")]);
    assert!(t.is_empty());
}

// ------------------------------------------------------------------- HTTP

#[tokio::test]
async fn a_tool_turn_round_trips_reasoning_over_http() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse(stream(&call_events(
            &["call_a", "call_b"],
            &["rs_1", "rs_2"],
        ))))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let mut done = text_events("All read.");
    done.push(completed());
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse(stream(&done)))
        .mount(&server)
        .await;
    let p = provider(&server);
    let first = p
        .complete(&assistant_calls(&[]), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(first.stop, StopReason::ToolUse);
    assert_eq!(first.usage.cache_write, 2000);
    assert_eq!(p.reasoning_table().len(), 1);
    let mut req = assistant_calls(&[]);
    req.messages.push(Message {
        role: Role::Assistant,
        blocks: first.blocks.clone(),
    });
    req.messages.push(Message {
        role: Role::User,
        blocks: vec![
            Block::ToolResult {
                tool_use_id: "call_a".into(),
                content: "a".into(),
                is_error: false,
            },
            Block::ToolResult {
                tool_use_id: "call_b".into(),
                content: "b".into(),
                is_error: false,
            },
        ],
    });
    let second = p.complete(&req, &mut VecSink::default()).await.unwrap();
    assert_eq!(second.blocks, vec![Block::Text("All read.".into())]);
    let seen = server.received_requests().await.unwrap();
    assert_eq!(seen.len(), 2);
    let body: Value = serde_json::from_slice(&seen[1].body).unwrap();
    assert_eq!(body["store"], json!(false));
    let t = types(&body);
    let at = t.iter().position(|x| x == "reasoning").unwrap();
    assert_eq!(
        &t[at..],
        [
            "reasoning",
            "reasoning",
            "function_call",
            "function_call",
            "function_call_output",
            "function_call_output"
        ]
    );
    assert_eq!(body["input"][at]["encrypted_content"], "enc-rs_1");
    assert_eq!(
        seen[0].headers.get("authorization").unwrap(),
        &format!("Bearer {KEY}")
    );

    // A fresh provider instance holds nothing and sends none.
    let fresh = provider(&server);
    assert!(fresh.reasoning_table().is_empty());
    fresh.complete(&req, &mut VecSink::default()).await.unwrap();
    let seen = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&seen[2].body).unwrap();
    assert!(!body.to_string().contains("enc-rs_"));
}

#[tokio::test]
async fn retries_429_before_anything_is_emitted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(429))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let mut done = text_events("Hello there.");
    done.push(completed());
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse(stream(&done)))
        .mount(&server)
        .await;
    let r = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap();
    assert_eq!(r.blocks, vec![Block::Text("Hello there.".into())]);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_failed_event_after_text_is_not_retried_and_hides_the_key() {
    let server = MockServer::start().await;
    let mut ev = text_events("Hello there.");
    ev.push(json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": format!("boom near {KEY}")}}}));
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse(stream(&ev)))
        .mount(&server)
        .await;
    let e = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    let shown = format!("{e} {e:?}");
    assert!(!shown.contains(KEY), "{shown}");
    assert!(shown.contains("[redacted]"), "{shown}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_4xx_body_never_carries_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(400).set_body_string(format!(
            "{{\"error\":{{\"message\":\"Unsupported value: 'reasoning.effort' near {KEY}\",\"type\":\"invalid_request_error\"}}}}"
        )))
        .mount(&server)
        .await;
    let e = provider(&server)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, ProviderError::BadRequest(m) if m.contains("reasoning.effort")),
        "{e}"
    );
    let shown = format!("{e} {e:?}");
    assert!(!shown.contains(KEY), "{shown}");
}

#[tokio::test]
async fn a_redirect_from_responses_is_refused_and_the_key_stays_home() {
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&second)
        .await;
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/responses", second.uri())),
        )
        .mount(&first)
        .await;
    let err = provider(&first)
        .complete(&conversation(), &mut VecSink::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("302"), "{err}");
    assert!(!err.to_string().contains(KEY), "{err}");
    assert!(second.received_requests().await.unwrap().is_empty());
}

// ------------------------------------------------------- bounds and edges

#[test]
fn reasoning_is_bounded_while_streaming_and_the_turn_completes() {
    use govrun_provider::responses::{
        MAX_REASONING_ITEMS, MAX_REASONING_RESPONSE_BYTES, ResponsesAssembler,
    };
    let mut asm = ResponsesAssembler::default();
    let mut sink = VecSink::default();
    let mut feed =
        |asm: &mut ResponsesAssembler, v: Value| asm.handle(&v.to_string(), &mut sink).unwrap();
    // Oversized items are dropped one by one.
    let big = "z".repeat(MAX_REASONING_ITEM_BYTES + 1);
    for i in 0..20u64 {
        feed(
            &mut asm,
            json!({"type": "response.output_item.done", "output_index": i, "item": {"type": "reasoning", "id": format!("rs_big_{i}"), "encrypted_content": big}}),
        );
    }
    // Many small ones stop at the count cap.
    for i in 0..200u64 {
        feed(
            &mut asm,
            json!({"type": "response.output_item.done", "output_index": 100 + i, "item": reasoning_item(&format!("rs_{i}"))}),
        );
    }
    for ev in call_events(&["call_a"], &[]) {
        feed(&mut asm, ev);
    }
    let shown = format!("{asm:?}");
    assert!(
        !shown.contains("enc-") && !shown.contains("zzzz"),
        "{shown}"
    );
    let (r, items) = asm.finish("", &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(items.len(), MAX_REASONING_ITEMS);
    assert_eq!(items[0], reasoning_item("rs_0"));

    // The per-response byte cap stops collecting.
    let mut asm = ResponsesAssembler::default();
    let mid = "m".repeat(200 * 1024);
    for i in 0..10u64 {
        asm.handle(&json!({"type": "response.output_item.done", "output_index": i, "item": {"type": "reasoning", "id": format!("rs_{i}"), "encrypted_content": mid}}).to_string(), &mut VecSink::default()).unwrap();
    }
    for ev in call_events(&["call_a"], &[]) {
        asm.handle(&ev.to_string(), &mut VecSink::default())
            .unwrap();
    }
    let (_, items) = asm.finish("", &mut VecSink::default()).unwrap();
    let bytes: usize = items.iter().map(|i| i.to_string().len()).sum();
    assert!(
        bytes <= MAX_REASONING_RESPONSE_BYTES && !items.is_empty(),
        "{bytes}"
    );
}

#[test]
fn too_many_output_items_is_a_stream_error() {
    let mut ev = Vec::new();
    for i in 0..300u64 {
        ev.push(json!({"type": "response.output_item.added", "output_index": i, "item": {"type": "function_call", "id": format!("fc_{i}"), "call_id": format!("c{i}"), "arguments": ""}}));
    }
    ev.push(completed());
    let e = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap_err();
    assert!(e.to_string().contains("256 output items"), "{e}");
}

#[test]
fn a_long_error_code_is_cut_to_64_characters() {
    let code = "c".repeat(500);
    let ev = json!({"type": "error", "code": code, "message": "nope"});
    let e = assemble_sse(&stream(&[ev]), &mut VecSink::default()).unwrap_err();
    let ProviderError::BadRequest(m) = e else {
        panic!("not a bad request")
    };
    assert_eq!(m, format!("{}: nope", "c".repeat(64)));
}

/// Chat Completions keeps the calls of a `length` stop (the turn loop runs
/// the calls whatever the stop reason); an incomplete Responses answer keeps
/// its finished calls the same way, with `MaxTokens`, and drops a call cut
/// off before its `output_item.done`.
#[test]
fn incomplete_at_max_output_tokens_keeps_finished_calls_like_chat_length() {
    let chat = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n";
    let c = govrun_provider::openai::assemble_sse(chat, &mut VecSink::default()).unwrap();
    assert_eq!(c.stop, StopReason::MaxTokens);
    assert!(matches!(&c.blocks[0], Block::ToolUse { id, .. } if id == "call_a"));

    let mut ev = call_events(&["call_a"], &["rs_1"]);
    ev.pop();
    ev.push(json!({"type": "response.output_item.added", "output_index": 9, "item": {"type": "function_call", "id": "fc_cut", "call_id": "call_cut", "name": "read", "arguments": ""}}));
    ev.push(json!({"type": "response.function_call_arguments.delta", "output_index": 9, "item_id": "fc_cut", "delta": "{\"pa"}));
    ev.push(incomplete("max_output_tokens"));
    let (r, items) = assemble_sse(&stream(&ev), &mut VecSink::default()).unwrap();
    assert_eq!(r.stop, StopReason::MaxTokens);
    assert_eq!(r.blocks.len(), 1);
    assert!(matches!(&r.blocks[0], Block::ToolUse { id, .. } if id == "call_a"));
    assert_eq!(items, vec![reasoning_item("rs_1")]);
}

#[test]
fn a_done_without_added_gives_one_tool_use() {
    let ev = vec![
        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_z", "name": "read", "arguments": "{\"path\":\"a\"}"}}),
        completed(),
    ];
    let mut sink = VecSink::default();
    let (r, _) = assemble_sse(&stream(&ev), &mut sink).unwrap();
    assert_eq!(
        r.blocks,
        vec![Block::ToolUse {
            id: "call_z".into(),
            name: "read".into(),
            input: json!({"path": "a"}),
        }]
    );
    assert!(
        sink.0
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolUseStart { id, .. } if id == "call_z"))
    );
}

#[test]
fn a_repeated_done_for_one_item_gives_exactly_one_tool_use() {
    let mut ev = call_events(&["call_a"], &[]);
    let done = ev
        .iter()
        .find(|e| e["type"] == "response.output_item.done")
        .cloned()
        .unwrap();
    let at = ev.len() - 1;
    ev.insert(at, done.clone());
    ev.insert(at, done);
    let mut sink = VecSink::default();
    let (r, _) = assemble_sse(&stream(&ev), &mut sink).unwrap();
    assert_eq!(r.blocks.len(), 1);
    let starts = sink
        .0
        .iter()
        .filter(|e| matches!(e, StreamEvent::ToolUseStart { .. }))
        .count();
    assert_eq!(starts, 1);
}

#[tokio::test]
async fn a_custom_base_without_responses_gets_a_plain_error() {
    for status in [404u16, 405] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/gateway/v1/responses"))
            .respond_with(ResponseTemplate::new(status).set_body_string(format!("no route {KEY}")))
            .mount(&server)
            .await;
        let base = format!("{}/gateway/v1", server.uri());
        let p = OpenAiProvider::new(OpenAiConfig::new(KEY).with_base_url(base), model())
            .unwrap()
            .with_retry(fast_retry());
        let e = p
            .complete(&conversation(), &mut VecSink::default())
            .await
            .unwrap_err();
        let ProviderError::BadRequest(m) = &e else {
            panic!("{e:?}")
        };
        assert!(
            m.starts_with(
                "127.0.0.1 does not serve the Responses API, which gpt-6-sol needs for tool calls"
            ),
            "{m}"
        );
        assert!(!m.contains(KEY) && !m.contains("gateway"), "{m}");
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
async fn a_rate_limit_wait_is_announced_on_the_responses_wire() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(429))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let mut done = text_events("Hello there.");
    done.push(completed());
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(sse(stream(&done)))
        .mount(&server)
        .await;
    let mut sink = WaitSink::default();
    provider(&server)
        .complete(&conversation(), &mut sink)
        .await
        .unwrap();
    assert_eq!(sink.waits.len(), 1, "{:?}", sink.waits);
    assert_eq!(sink.waits[0].0, 1);
}
