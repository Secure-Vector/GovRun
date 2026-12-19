//! The Bedrock provider (cargo feature `bedrock`): request and stream
//! mapping as table tests, and whole calls replayed from recorded
//! event-stream frames through the SDK with no socket.
#![cfg(feature = "bedrock")]

use std::time::Duration;

use aws_credential_types::Credentials;
use aws_credential_types::credential_feature::AwsCredentialFeature as F;
use aws_credential_types::provider::SharedCredentialsProvider;
use aws_sdk_bedrockruntime::types as bt;
use aws_smithy_runtime_api::client::http::SharedHttpClient;
use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
use aws_smithy_runtime_api::http::StatusCode;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message as Frame};
use aws_smithy_types::{Document, Number};
use govrun_provider::bedrock::replay::Replay;
use govrun_provider::bedrock::{
    BedrockConfig, BedrockProvider, ConverseAssembler, TOOL_HISTORY_WITHOUT_TOOLS, classify,
    converse_parts, credential_source, pick_region, sso_region_of, stop_reason, to_document,
    usage_of,
};
use govrun_provider::{
    Block, Catalog, Effort, EffortMap, Message, ModelInfo, Provider, ProviderError, Request,
    RetryPolicy, Role, StopReason, StreamEvent, SystemBlock, ToolSpec, Usage, UserEgressAllow,
    VecSink,
};
use serde_json::{Value, json};

const MODEL: &str = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
const REGION: &str = "us-east-1";
/// Sentinel credentials: fake, shaped like real ones.
const KEY_ID: &str = "AKIAGOVRUNSENTINEL01";
const SECRET: &str = "govrunSentinelSecret/AccessKey+0123456789ab";

fn model() -> ModelInfo {
    Catalog::bundled().get(MODEL).cloned().expect("bundled")
}

fn effort_model() -> ModelInfo {
    let mut m = model();
    m.effort = EffortMap::BedrockAnthropic;
    m
}

fn tool(name: &str, cache: bool) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: format!("{name} tool"),
        input_schema: json!({"type": "object", "properties": {"cmd": {"type": "string"}}}),
        cache,
    }
}

fn full_request() -> Request {
    Request {
        system: vec![
            SystemBlock {
                text: "L0 rules".into(),
                cache: true,
                tail: false,
            },
            SystemBlock {
                text: "L1 notes".into(),
                cache: false,
                tail: false,
            },
        ],
        messages: vec![
            Message::user_text("list files"),
            Message {
                role: Role::Assistant,
                blocks: vec![
                    Block::Text("running".into()),
                    Block::ToolUse {
                        id: "toolu_1".into(),
                        name: "bash".into(),
                        input: json!({"cmd": "ls", "n": 2, "neg": -1, "f": 0.5}),
                    },
                ],
            },
            Message {
                role: Role::User,
                blocks: vec![
                    Block::ToolResult {
                        tool_use_id: "toolu_1".into(),
                        content: "no such dir".into(),
                        is_error: true,
                    },
                    Block::Text("note".into()),
                ],
            },
        ],
        tools: vec![tool("bash", true), tool("read", false)],
        max_output: 999_999,
        effort: Some(Effort::High),
        deadline: None,
    }
}

// ------------------------------------------------------------ request map

#[test]
fn every_block_kind_maps_to_its_converse_block() {
    let p = converse_parts(&model(), &full_request()).unwrap();
    // System: L0, its cache point, L1 (not cached: no second point).
    assert_eq!(p.system.len(), 3);
    assert_eq!(p.system[0], bt::SystemContentBlock::Text("L0 rules".into()));
    assert!(matches!(p.system[1], bt::SystemContentBlock::CachePoint(_)));
    assert_eq!(p.system[2], bt::SystemContentBlock::Text("L1 notes".into()));

    assert_eq!(p.messages.len(), 3);
    assert_eq!(p.messages[0].role, bt::ConversationRole::User);
    assert_eq!(p.messages[1].role, bt::ConversationRole::Assistant);
    let a = &p.messages[1].content;
    assert_eq!(a[0], bt::ContentBlock::Text("running".into()));
    let bt::ContentBlock::ToolUse(u) = &a[1] else {
        panic!("{a:?}")
    };
    assert_eq!(
        (u.tool_use_id.as_str(), u.name.as_str()),
        ("toolu_1", "bash")
    );
    let Document::Object(o) = &u.input else {
        panic!()
    };
    assert_eq!(o["cmd"], Document::String("ls".into()));
    assert_eq!(o["n"], Document::Number(Number::PosInt(2)));
    assert_eq!(o["neg"], Document::Number(Number::NegInt(-1)));
    assert_eq!(o["f"], Document::Number(Number::Float(0.5)));

    // The failed tool call's result carries `status: error`; the cache
    // point sits on the block before the trailing note.
    let r = &p.messages[2].content;
    let bt::ContentBlock::ToolResult(res) = &r[0] else {
        panic!("{r:?}")
    };
    assert_eq!(res.tool_use_id, "toolu_1");
    assert_eq!(res.status, Some(bt::ToolResultStatus::Error));
    assert_eq!(
        res.content,
        vec![bt::ToolResultContentBlock::Text("no such dir".into())]
    );
    assert!(matches!(r[1], bt::ContentBlock::CachePoint(_)));
    assert_eq!(r[2], bt::ContentBlock::Text("note".into()));

    // Tools: specs with the schema under `inputSchema.json`, a cache point
    // after the last cached one.
    let tc = p.tool_config.unwrap();
    assert_eq!(tc.tools.len(), 3);
    let bt::Tool::ToolSpec(spec) = &tc.tools[0] else {
        panic!()
    };
    assert_eq!(spec.name, "bash");
    assert_eq!(spec.description.as_deref(), Some("bash tool"));
    assert_eq!(
        spec.input_schema,
        Some(bt::ToolInputSchema::Json(to_document(
            &full_request().tools[0].input_schema
        )))
    );
    assert!(matches!(tc.tools[1], bt::Tool::CachePoint(_)));

    // maxTokens is clamped to the model's limit.
    assert_eq!(p.inference.max_tokens, Some(64_000));
    // The bundled Haiku rows send no effort.
    assert_eq!(p.additional, None);
}

#[test]
fn effort_rides_in_additional_model_request_fields() {
    let p = converse_parts(&effort_model(), &full_request()).unwrap();
    let Some(Document::Object(o)) = p.additional else {
        panic!("{:?}", p.additional)
    };
    assert_eq!(
        o["output_config"],
        to_document(&json!({"effort": "high"})),
        "Anthropic's setting, not a Converse field"
    );
    let mut none = full_request();
    none.effort = None;
    assert_eq!(
        converse_parts(&effort_model(), &none).unwrap().additional,
        None
    );
}

#[test]
fn no_cache_points_without_a_cached_prefix_and_no_blank_text() {
    let req = Request {
        system: vec![SystemBlock {
            text: "s".into(),
            cache: false,
            tail: false,
        }],
        messages: vec![
            Message::user_text("a"),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text(String::new())],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    tool_use_id: "t".into(),
                    content: String::new(),
                    is_error: false,
                }],
            },
        ],
        tools: vec![tool("bash", false)],
        max_output: 100,
        ..Request::default()
    };
    let p = converse_parts(&model(), &req).unwrap();
    assert_eq!(p.system, vec![bt::SystemContentBlock::Text("s".into())]);
    let all = p.messages.iter().flat_map(|m| m.content.iter());
    assert!(
        !all.clone()
            .any(|c| matches!(c, bt::ContentBlock::CachePoint(_)))
    );
    // Converse refuses blank text: a stand-in goes instead.
    assert_eq!(
        p.messages[1].content,
        vec![bt::ContentBlock::Text("(empty)".into())]
    );
    let bt::ContentBlock::ToolResult(r) = &p.messages[2].content[0] else {
        panic!()
    };
    assert_eq!(
        r.content,
        vec![bt::ToolResultContentBlock::Text("(empty)".into())]
    );
    assert_eq!(r.status, Some(bt::ToolResultStatus::Success));
    assert_eq!(p.inference.max_tokens, Some(100));
}

#[test]
fn tool_history_without_tools_is_refused_not_turned_into_user_text() {
    let mut req = full_request();
    req.tools.clear();
    assert_eq!(
        converse_parts(&model(), &req).unwrap_err(),
        ProviderError::BadRequest(TOOL_HISTORY_WITHOUT_TOOLS.to_string())
    );
    // Text-only history without tools is fine.
    let plain = Request {
        messages: vec![Message::user_text("summarise")],
        max_output: 10,
        ..Request::default()
    };
    assert!(
        converse_parts(&model(), &plain)
            .unwrap()
            .tool_config
            .is_none()
    );
}

#[test]
fn whitespace_only_text_is_dropped() {
    let req = Request {
        messages: vec![
            Message {
                role: Role::User,
                blocks: vec![Block::Text("  \n\t".into()), Block::Text("real".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text(" ".into())],
            },
        ],
        max_output: 10,
        ..Request::default()
    };
    let p = converse_parts(&model(), &req).unwrap();
    assert_eq!(
        p.messages[0].content,
        vec![bt::ContentBlock::Text("real".into())]
    );
    assert_eq!(
        p.messages[1].content,
        vec![bt::ContentBlock::Text("(empty)".into())]
    );
}

#[test]
fn cache_points_go_only_to_anthropic_claude_ids() {
    let mut other = model();
    other.id = "us.amazon.nova-pro-v1:0".into();
    let p = converse_parts(&other, &full_request()).unwrap();
    assert!(
        !p.system
            .iter()
            .any(|b| matches!(b, bt::SystemContentBlock::CachePoint(_)))
    );
    assert!(
        !p.tool_config
            .unwrap()
            .tools
            .iter()
            .any(|t| matches!(t, bt::Tool::CachePoint(_)))
    );
    assert!(
        !p.messages
            .iter()
            .flat_map(|m| m.content.iter())
            .any(|c| matches!(c, bt::ContentBlock::CachePoint(_)))
    );
    // The Claude profile id keeps them.
    let claude = converse_parts(&model(), &full_request()).unwrap();
    assert!(
        claude
            .system
            .iter()
            .any(|b| matches!(b, bt::SystemContentBlock::CachePoint(_)))
    );
}

#[test]
fn the_sso_region_comes_from_the_profile_or_its_sso_session() {
    use aws_types::os_shim_internal::{Env, Fs};
    let load = |config: &str, profile: &str| {
        let fs = Fs::from_slice(&[("/home/u/.aws/config", config)]);
        let env = Env::from_slice(&[("HOME", "/home/u"), ("AWS_PROFILE", profile)]);
        let set = futures_block(aws_config::profile::load(
            &fs,
            &env,
            &aws_runtime::env_config::file::EnvConfigFiles::default(),
            None,
        ))
        .unwrap();
        sso_region_of(&set)
    };
    let config = "[profile direct]\nsso_region = eu-west-1\nregion = us-east-1\n\n[profile viasession]\nsso_session = corp\nregion = us-east-1\n\n[sso-session corp]\nsso_region = ap-southeast-2\n\n[profile bad]\nsso_region = eu-west-1.evil.com\n\n[profile keys]\nregion = us-east-1\n";
    assert_eq!(load(config, "direct").as_deref(), Some("eu-west-1"));
    assert_eq!(
        load(config, "viasession").as_deref(),
        Some("ap-southeast-2")
    );
    assert_eq!(load(config, "bad"), None);
    assert_eq!(load(config, "keys"), None);

    // The config pins the SSO hosts of that region, and drops a bad one.
    let c = BedrockConfig::new(REGION, None, None, false, UserEgressAllow::none())
        .unwrap()
        .with_sso_region(Some("eu-west-1".into()));
    assert_eq!(c.sso_region(), Some("eu-west-1"));
    let bad = c.clone().with_sso_region(Some("evil.example".into()));
    assert_eq!(bad.sso_region(), None);
}

/// Runs a future to completion on a fresh current-thread runtime.
fn futures_block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

// ------------------------------------------------------------- stream map

fn start_tool(i: i32, id: &str, name: &str) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::ContentBlockStart(
        bt::ContentBlockStartEvent::builder()
            .content_block_index(i)
            .start(bt::ContentBlockStart::ToolUse(
                bt::ToolUseBlockStart::builder()
                    .tool_use_id(id)
                    .name(name)
                    .build()
                    .unwrap(),
            ))
            .build()
            .unwrap(),
    )
}

fn text_delta(i: i32, s: &str) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::ContentBlockDelta(
        bt::ContentBlockDeltaEvent::builder()
            .content_block_index(i)
            .delta(bt::ContentBlockDelta::Text(s.into()))
            .build()
            .unwrap(),
    )
}

fn tool_delta(i: i32, s: &str) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::ContentBlockDelta(
        bt::ContentBlockDeltaEvent::builder()
            .content_block_index(i)
            .delta(bt::ContentBlockDelta::ToolUse(
                bt::ToolUseBlockDelta::builder().input(s).build().unwrap(),
            ))
            .build()
            .unwrap(),
    )
}

fn stop_block(i: i32) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::ContentBlockStop(
        bt::ContentBlockStopEvent::builder()
            .content_block_index(i)
            .build()
            .unwrap(),
    )
}

fn message_stop(reason: &str) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::MessageStop(
        bt::MessageStopEvent::builder()
            .stop_reason(bt::StopReason::from(reason))
            .build()
            .unwrap(),
    )
}

fn metadata(i: i32, o: i32, read: Option<i32>, write: Option<i32>) -> bt::ConverseStreamOutput {
    bt::ConverseStreamOutput::Metadata(
        bt::ConverseStreamMetadataEvent::builder()
            .usage(
                bt::TokenUsage::builder()
                    .input_tokens(i)
                    .output_tokens(o)
                    .total_tokens(i + o)
                    .set_cache_read_input_tokens(read)
                    .set_cache_write_input_tokens(write)
                    .build()
                    .unwrap(),
            )
            .build(),
    )
}

#[test]
fn a_text_and_tool_stream_assembles_with_exact_usage() {
    let mut asm = ConverseAssembler::default();
    let mut sink = VecSink::default();
    for ev in [
        text_delta(0, "Hel"),
        text_delta(0, "lo"),
        stop_block(0),
        start_tool(1, "tooluse_abc", "bash"),
        tool_delta(1, "{\"cmd\":"),
        tool_delta(1, "\"ls\"}"),
        stop_block(1),
        message_stop("tool_use"),
        metadata(12, 34, Some(100), Some(7)),
    ] {
        asm.handle(ev, &mut sink).unwrap();
    }
    let r = asm.finish(&mut sink, MODEL).unwrap();
    assert_eq!(
        r.blocks,
        vec![
            Block::Text("Hello".into()),
            Block::ToolUse {
                id: "tooluse_abc".into(),
                name: "bash".into(),
                input: json!({"cmd": "ls"}),
            },
        ]
    );
    assert_eq!(r.stop, StopReason::ToolUse);
    let u = Usage {
        input: 12,
        output: 34,
        cache_read: 100,
        cache_write: 7,
    };
    assert_eq!(r.usage, u);
    assert!(r.usage_reported);
    assert_eq!(
        sink.0,
        vec![
            StreamEvent::TextDelta("Hel".into()),
            StreamEvent::TextDelta("lo".into()),
            StreamEvent::BlockDone,
            StreamEvent::ToolUseStart {
                id: "tooluse_abc".into(),
                name: "bash".into()
            },
            StreamEvent::ToolUseInputDelta {
                id: "tooluse_abc".into(),
                partial_json: "{\"cmd\":".into()
            },
            StreamEvent::ToolUseInputDelta {
                id: "tooluse_abc".into(),
                partial_json: "\"ls\"}".into()
            },
            StreamEvent::BlockDone,
            StreamEvent::Done(u),
        ]
    );
}

#[test]
fn stop_reasons_map_and_unknown_ones_are_kept() {
    for (wire, want) in [
        ("end_turn", StopReason::EndTurn),
        ("tool_use", StopReason::ToolUse),
        ("max_tokens", StopReason::MaxTokens),
        ("stop_sequence", StopReason::StopSequence),
        ("guardrail_intervened", StopReason::Refusal),
        ("content_filtered", StopReason::Refusal),
        ("refusal", StopReason::Refusal),
        (
            "model_context_window_exceeded",
            StopReason::Other("model_context_window_exceeded".into()),
        ),
    ] {
        assert_eq!(stop_reason(wire), want, "{wire}");
        let mut asm = ConverseAssembler::default();
        let mut sink = VecSink::default();
        asm.handle(message_stop(wire), &mut sink).unwrap();
        assert_eq!(asm.finish(&mut sink, MODEL).unwrap().stop, want, "{wire}");
    }
}

#[test]
fn usage_shapes_and_a_stream_without_usage() {
    let bare = bt::TokenUsage::builder()
        .input_tokens(5)
        .output_tokens(6)
        .total_tokens(11)
        .build()
        .unwrap();
    assert_eq!(
        usage_of(&bare),
        Usage {
            input: 5,
            output: 6,
            cache_read: 0,
            cache_write: 0
        }
    );
    let negative = bt::TokenUsage::builder()
        .input_tokens(-3)
        .output_tokens(1)
        .total_tokens(0)
        .build()
        .unwrap();
    assert_eq!(usage_of(&negative).input, 0);
    // No metadata: zero means unknown, and Done still goes out once.
    let mut asm = ConverseAssembler::default();
    let mut sink = VecSink::default();
    asm.handle(text_delta(0, "x"), &mut sink).unwrap();
    asm.handle(stop_block(0), &mut sink).unwrap();
    asm.handle(message_stop("end_turn"), &mut sink).unwrap();
    let r = asm.finish(&mut sink, MODEL).unwrap();
    assert!(!r.usage_reported);
    assert_eq!(sink.0.last(), Some(&StreamEvent::Done(Usage::default())));
}

#[test]
fn malformed_streams_are_errors() {
    let mut sink = VecSink::default();
    let mut asm = ConverseAssembler::default();
    assert!(asm.handle(tool_delta(3, "{}"), &mut sink).is_err());
    let mut asm = ConverseAssembler::default();
    assert!(asm.handle(stop_block(0), &mut sink).is_err());
    let mut asm = ConverseAssembler::default();
    asm.handle(text_delta(0, "partial"), &mut sink).unwrap();
    assert!(matches!(
        asm.finish(&mut sink, MODEL),
        Err(ProviderError::Transport(m)) if m.contains("before messageStop")
    ));
    // A repeated or malformed tool id gets one of ours.
    let mut asm = ConverseAssembler::default();
    asm.handle(start_tool(0, "dup", "a"), &mut sink).unwrap();
    asm.handle(stop_block(0), &mut sink).unwrap();
    asm.handle(start_tool(1, "dup", "b"), &mut sink).unwrap();
    asm.handle(stop_block(1), &mut sink).unwrap();
    asm.handle(start_tool(2, "bad id!", "c"), &mut sink)
        .unwrap();
    asm.handle(stop_block(2), &mut sink).unwrap();
    asm.handle(message_stop("tool_use"), &mut sink).unwrap();
    let ids: Vec<String> = asm
        .finish(&mut sink, MODEL)
        .unwrap()
        .blocks
        .into_iter()
        .map(|b| match b {
            Block::ToolUse { id, .. } => id,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids[0], "dup");
    assert_ne!(ids[1], "dup");
    assert_ne!(ids[2], "bad id!");
}

// ------------------------------------------------------------------ errors

fn denied(msg: Option<&str>) -> String {
    let ProviderError::BadRequest(m) =
        classify(Some("AccessDeniedException"), msg, Some(403), MODEL, REGION)
    else {
        panic!()
    };
    m
}

#[test]
fn access_denied_leads_with_aws_own_sentence() {
    let said = "anthropic.claude-haiku-5-5 is not available for this account. Contact AWS Sales";
    let m = denied(Some(said));
    let lead = format!("AWS denied access to model `{MODEL}` in {REGION}: {said} · enable");
    assert!(m.starts_with(&lead), "{m}");
    assert!(m.contains("Bedrock console"), "{m}");
    // The reason sits inside the first 200 characters, where the
    // transcript keeps it.
    let at = m.find("not available for this account").unwrap();
    assert!(m[..at].chars().count() < 200, "{m}");
}

#[test]
fn access_denied_scrubs_ids_and_caps_the_aws_sentence() {
    let m = denied(Some(
        "User arn:aws:iam::123456789012:user/bob (AKIAABCDEFGHIJKLMNOP) in account 123456789012 may not call it",
    ));
    for leak in ["arn:aws", "123456789012", "AKIAABCDEFGHIJKLMNOP"] {
        assert!(!m.contains(leak), "{leak} in {m}");
    }
    for form in [
        "account:123456789012",
        "account=123456789012",
        "123456789012/role",
        "(123456789012)",
    ] {
        let m = denied(Some(&format!("not allowed for {form} here")));
        assert!(!m.contains("123456789012"), "{form}: {m}");
        assert!(m.contains("[account]"), "{form}: {m}");
    }
    // Other digit runs stay.
    assert!(denied(Some("code 1234567890123 x")).contains("1234567890123"));
    let long = denied(Some(&"word ".repeat(100)));
    let body = long.split_once(": ").unwrap().1;
    let why = body.split_once(" · enable").unwrap().0;
    assert!(why.chars().count() <= 200, "{}", why.chars().count());
}

#[test]
fn access_denied_with_no_message_is_the_hint_alone() {
    for none in [None, Some(""), Some("  ")] {
        let m = denied(none);
        assert!(!m.contains(" · enable"), "{m}");
        assert!(m.ends_with("bedrock:InvokeModelWithResponseStream"), "{m}");
    }
}

#[test]
fn a_server_error_masks_account_ids_in_what_aws_said() {
    let ProviderError::Transport(m) = classify(
        Some("InternalServerException"),
        Some("failed for arn:aws:iam::123456789012:role/x account:123456789012"),
        Some(500),
        MODEL,
        REGION,
    ) else {
        panic!()
    };
    assert!(!m.contains("123456789012") && !m.contains("arn:aws"), "{m}");
}

#[test]
fn errors_map_to_the_harness_classes_with_plain_messages() {
    let c = |code: &str, msg: &str, status: Option<u16>| {
        classify(Some(code), Some(msg), status, MODEL, REGION)
    };
    assert_eq!(
        c("ThrottlingException", "slow down", Some(429)),
        ProviderError::RateLimited { retry_after: None }
    );
    assert_eq!(
        c("ServiceUnavailableException", "", Some(503)),
        ProviderError::Overloaded
    );
    assert_eq!(
        c("ModelNotReadyException", "", Some(429)),
        ProviderError::Overloaded
    );
    assert!(matches!(
        c("InternalServerException", "", Some(500)),
        ProviderError::Transport(_)
    ));
    assert!(matches!(
        c("ModelStreamErrorException", "", None),
        ProviderError::Transport(_)
    ));

    let ProviderError::BadRequest(m) = c(
        "AccessDeniedException",
        "You don't have access to the model with the specified model ID.",
        Some(403),
    ) else {
        panic!()
    };
    assert!(m.contains(MODEL) && m.contains(REGION), "{m}");
    assert!(
        m.contains("Bedrock console") && m.contains("Model access"),
        "{m}"
    );
    // A 403 with no code says the same.
    let ProviderError::BadRequest(m403) = classify(None, None, Some(403), MODEL, REGION) else {
        panic!()
    };
    assert!(m403.contains("Model access"), "{m403}");

    let ProviderError::BadRequest(v) = c(
        "ValidationException",
        "The provided model identifier is invalid.",
        Some(400),
    ) else {
        panic!()
    };
    assert!(
        v.contains("list-foundation-models") && v.contains(MODEL),
        "{v}"
    );
    assert_eq!(
        c("ValidationException", "messages: blank text", Some(400)),
        ProviderError::BadRequest("messages: blank text".into())
    );
    let ProviderError::BadRequest(e) = c("ExpiredTokenException", "expired", Some(403)) else {
        panic!()
    };
    assert!(e.contains("refresh"), "{e}");
    assert_eq!(
        classify(None, None, Some(429), MODEL, REGION),
        ProviderError::RateLimited { retry_after: None }
    );
    assert!(matches!(
        classify(None, None, Some(502), MODEL, REGION),
        ProviderError::Transport(_)
    ));
}

#[test]
fn region_order_is_env_then_profile_then_config() {
    let env = |k: &str| match k {
        "AWS_REGION" => Some("eu-west-1".to_string()),
        "AWS_DEFAULT_REGION" => Some("us-west-2".to_string()),
        _ => None,
    };
    let none = |_: &str| None;
    let blank = |_: &str| Some("  ".to_string());
    let default_only = |k: &str| (k == "AWS_DEFAULT_REGION").then(|| "us-west-2".to_string());
    assert_eq!(
        pick_region(&env, Some("ap-south-1".into()), Some("x")).as_deref(),
        Some("eu-west-1")
    );
    assert_eq!(
        pick_region(&default_only, None, None).as_deref(),
        Some("us-west-2")
    );
    assert_eq!(
        pick_region(&none, Some("ap-south-1".into()), Some("ca-central-1")).as_deref(),
        Some("ap-south-1")
    );
    assert_eq!(
        pick_region(&blank, None, Some("ca-central-1")).as_deref(),
        Some("ca-central-1")
    );
    assert_eq!(pick_region(&none, None, None), None);
}

#[test]
fn the_audit_names_the_credential_source_never_a_key() {
    let with = |fs: Vec<F>| {
        let mut c = Credentials::new(KEY_ID, SECRET, None, None, "test");
        c.set_property(fs);
        credential_source(&c, "work")
    };
    assert_eq!(with(vec![F::CredentialsEnvVars]), "env");
    assert_eq!(with(vec![F::CredentialsSso, F::CredentialsProfile]), "sso");
    assert_eq!(
        with(vec![F::CredentialsStsAssumeRole, F::CredentialsProfile]),
        "role"
    );
    assert_eq!(with(vec![F::CredentialsProfile]), "profile:work");
    assert_eq!(with(vec![F::CredentialsImds]), "imds");
    assert_eq!(with(vec![]), "aws");
    for f in [vec![F::CredentialsEnvVars], vec![F::CredentialsProfile]] {
        let s = with(f);
        assert!(!s.contains(KEY_ID) && !s.contains(SECRET), "{s}");
    }
}

#[test]
fn a_config_pins_its_endpoint_and_refuses_a_bad_region() {
    let none = UserEgressAllow::none();
    let c = BedrockConfig::new(REGION, None, None, false, none.clone()).unwrap();
    assert_eq!(
        c.endpoint_url(),
        "https://bedrock-runtime.us-east-1.amazonaws.com"
    );
    assert_eq!(c.profile, "default");
    assert!(!c.imds);
    assert!(BedrockConfig::new("us-east-1.evil.com", None, None, false, none.clone()).is_err());
    assert!(
        BedrockConfig::new(
            REGION,
            Some("https://evil.example".into()),
            None,
            false,
            none.clone()
        )
        .is_err()
    );
    let local = BedrockConfig::new(
        REGION,
        Some("http://127.0.0.1:9/".into()),
        Some("dev".into()),
        false,
        none,
    )
    .unwrap();
    assert_eq!(local.endpoint_url(), "http://127.0.0.1:9");
    assert_eq!(local.profile, "dev");
}

// ---------------------------------------------------- replayed whole calls

/// One event-stream frame as Bedrock sends it.
fn frame(event_type: &str, payload: Value) -> Vec<u8> {
    let msg = Frame::new(payload.to_string().into_bytes())
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String(event_type.to_string().into()),
        ))
        .add_header(Header::new(
            ":content-type",
            HeaderValue::String("application/json".into()),
        ));
    let mut out = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&msg, &mut out).unwrap();
    out
}

fn exception_frame(kind: &str, message: &str) -> Vec<u8> {
    let msg = Frame::new(json!({ "message": message }).to_string().into_bytes())
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("exception".into()),
        ))
        .add_header(Header::new(
            ":exception-type",
            HeaderValue::String(kind.to_string().into()),
        ))
        .add_header(Header::new(
            ":content-type",
            HeaderValue::String("application/json".into()),
        ));
    let mut out = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&msg, &mut out).unwrap();
    out
}

/// A recorded text-and-tool answer, frame by frame.
fn recorded_stream() -> Vec<u8> {
    [
        frame("messageStart", json!({"role": "assistant"})),
        frame("contentBlockDelta", json!({"contentBlockIndex": 0, "delta": {"text": "On it"}})),
        frame("contentBlockStop", json!({"contentBlockIndex": 0})),
        frame(
            "contentBlockStart",
            json!({"contentBlockIndex": 1, "start": {"toolUse": {"toolUseId": "tooluse_r1", "name": "bash"}}}),
        ),
        frame(
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {"toolUse": {"input": "{\"cmd\":\"ls\"}"}}}),
        ),
        frame("contentBlockStop", json!({"contentBlockIndex": 1})),
        frame("messageStop", json!({"stopReason": "tool_use"})),
        frame(
            "metadata",
            json!({"usage": {"inputTokens": 21, "outputTokens": 9, "totalTokens": 40, "cacheReadInputTokens": 8, "cacheWriteInputTokens": 2}, "metrics": {"latencyMs": 120}}),
        ),
    ]
    .concat()
}

fn ok_response(body: Vec<u8>) -> HttpResponse {
    let mut r = HttpResponse::new(StatusCode::try_from(200).unwrap(), SdkBody::from(body));
    r.headers_mut()
        .insert("content-type", "application/vnd.amazon.eventstream");
    r
}

fn error_response(status: u16, kind: &'static str, message: &str) -> HttpResponse {
    let mut r = HttpResponse::new(
        StatusCode::try_from(status).unwrap(),
        SdkBody::from(json!({ "message": message }).to_string()),
    );
    r.headers_mut().insert("content-type", "application/json");
    r.headers_mut().insert("x-amzn-errortype", kind);
    r
}

fn creds() -> SharedCredentialsProvider {
    SharedCredentialsProvider::new(Credentials::new(KEY_ID, SECRET, None, None, "test"))
}

fn provider_on(
    replay: &Replay,
    endpoint: Option<&str>,
    allow: UserEgressAllow,
) -> Result<BedrockProvider, ProviderError> {
    let cfg = BedrockConfig::new(REGION, endpoint.map(str::to_string), None, false, allow)?;
    Ok(
        BedrockProvider::with_parts(cfg, model(), SharedHttpClient::new(replay.clone()), creds())?
            .with_retry(RetryPolicy {
                max_retries: 2,
                base: Duration::from_millis(1),
                max_wait: Duration::from_millis(5),
            }),
    )
}

fn short_request() -> Request {
    Request {
        system: vec![SystemBlock {
            text: "be brief".into(),
            cache: false,
            tail: false,
        }],
        messages: vec![Message::user_text("list files")],
        tools: vec![tool("bash", false)],
        max_output: 512,
        ..Request::default()
    }
}

#[tokio::test]
async fn a_recorded_stream_replays_to_events_a_response_and_the_wire_shape() {
    let replay = Replay::new(vec![ok_response(recorded_stream())]);
    let p = provider_on(&replay, None, UserEgressAllow::none()).unwrap();
    let mut sink = VecSink::default();
    let r = p.complete(&short_request(), &mut sink).await.unwrap();
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(
        r.blocks,
        vec![
            Block::Text("On it".into()),
            Block::ToolUse {
                id: "tooluse_r1".into(),
                name: "bash".into(),
                input: json!({"cmd": "ls"})
            }
        ]
    );
    assert_eq!(
        r.usage,
        Usage {
            input: 21,
            output: 9,
            cache_read: 8,
            cache_write: 2
        }
    );
    assert!(r.usage_reported);
    assert_eq!(r.model, MODEL);
    assert_eq!(
        sink.0.first(),
        Some(&StreamEvent::TextDelta("On it".into()))
    );

    // The request: the computed host, the Converse Stream path for the
    // profile id, a SigV4 signature naming the key id (never the secret),
    // and the Converse JSON body.
    let reqs = replay.sent();
    assert_eq!(reqs.len(), 1);
    let uri = reqs[0].uri.as_str();
    assert!(
        uri.starts_with("https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-haiku-4-5-20251001-v1"),
        "{uri}"
    );
    assert!(uri.ends_with("/converse-stream"), "{uri}");
    let auth = reqs[0].header("authorization").unwrap_or_default();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256") && auth.contains(KEY_ID),
        "{auth}"
    );
    assert!(auth.contains("/us-east-1/bedrock/aws4_request"), "{auth}");
    let body: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["system"], json!([{"text": "be brief"}]));
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{"text": "list files"}]}])
    );
    assert_eq!(body["inferenceConfig"], json!({"maxTokens": 512}));
    assert_eq!(body["toolConfig"]["tools"][0]["toolSpec"]["name"], "bash");
    assert_eq!(
        body["toolConfig"]["tools"][0]["toolSpec"]["inputSchema"]["json"]["type"],
        "object"
    );
    assert!(body.get("additionalModelRequestFields").is_none());
    let wire = String::from_utf8_lossy(&reqs[0].body).to_string();
    for (k, v) in &reqs[0].headers {
        assert!(!v.contains(SECRET), "{k}");
    }
    assert!(!wire.contains(SECRET) && !uri.contains(SECRET));
    // The audit route names region and source, never the key.
    let route = p.audit_route().unwrap();
    assert_eq!(route, "region us-east-1, credentials aws");
    assert!(!route.contains(KEY_ID));
}

#[tokio::test]
async fn throttling_is_retried_before_output_and_access_denied_is_plain() {
    let replay = Replay::new(vec![
        error_response(429, "ThrottlingException", "Too many requests"),
        ok_response(recorded_stream()),
    ]);
    let p = provider_on(&replay, None, UserEgressAllow::none()).unwrap();
    let r = p.complete(&short_request(), &mut VecSink::default()).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(replay.sent().len(), 2);

    let denied = Replay::new(vec![error_response(
        403,
        "AccessDeniedException",
        &format!("You don't have access to the model with the specified model ID. key {KEY_ID}"),
    )]);
    let p = provider_on(&denied, None, UserEgressAllow::none()).unwrap();
    let e = p
        .complete(&short_request(), &mut VecSink::default())
        .await
        .unwrap_err();
    let ProviderError::BadRequest(m) = &e else {
        panic!("{e:?}")
    };
    assert!(
        m.contains(MODEL) && m.contains(REGION) && m.contains("Model access"),
        "{m}"
    );
    assert!(!m.contains(KEY_ID), "the key id is scrubbed: {m}");
    assert_eq!(denied.sent().len(), 1, "not retried");
}

#[tokio::test]
async fn an_in_stream_exception_after_output_is_not_retried() {
    let body = [
        frame("messageStart", json!({"role": "assistant"})),
        frame(
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"text": "par"}}),
        ),
        exception_frame("throttlingException", "slow down"),
    ]
    .concat();
    let replay = Replay::new(vec![ok_response(body), ok_response(recorded_stream())]);
    let p = provider_on(&replay, None, UserEgressAllow::none()).unwrap();
    let mut sink = VecSink::default();
    let e = p.complete(&short_request(), &mut sink).await.unwrap_err();
    assert_eq!(e, ProviderError::RateLimited { retry_after: None });
    assert_eq!(replay.sent().len(), 1, "output had started");
    assert_eq!(sink.0, vec![StreamEvent::TextDelta("par".into())]);
}

#[tokio::test]
async fn the_pin_stops_a_request_to_a_host_it_did_not_check() {
    // The SDK is pointed at the computed host only; a loopback override is
    // allowed and reaches the client.
    let replay = Replay::new(vec![ok_response(recorded_stream())]);
    let p = provider_on(
        &replay,
        Some("http://127.0.0.1:9100"),
        UserEgressAllow::none(),
    )
    .unwrap();
    p.complete(&short_request(), &mut VecSink::default())
        .await
        .unwrap();
    let uri = replay.sent()[0].uri.clone();
    assert!(uri.starts_with("http://127.0.0.1:9100/model/"), "{uri}");
    // A foreign override never builds a provider at all.
    let e = provider_on(
        &replay,
        Some("https://evil.example"),
        UserEgressAllow::none(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("not in [egress].allow"), "{e}");
}

#[test]
fn the_read_timeout_reaches_the_sdk_client_too() {
    let replay = Replay::new(vec![]);
    let p = provider_on(&replay, None, UserEgressAllow::none()).unwrap();
    assert_eq!(p.sdk_read_timeout(), Some(Duration::from_secs(90)));
    let p = p.with_read_timeout(Duration::from_secs(5));
    assert_eq!(p.sdk_read_timeout(), Some(Duration::from_secs(5)));
}

/// The GPT and Nova rows of the catalog send no cache point
/// anywhere (system, tools, messages), even for a request whose prefix is
/// marked for caching; the Claude rows still do.
#[test]
fn nova_and_gpt_rows_send_no_cache_points() {
    let c = Catalog::bundled();
    let mut checked = 0;
    for m in c
        .iter()
        .filter(|m| m.api == govrun_provider::ProviderKind::Bedrock)
    {
        let p = converse_parts(m, &full_request()).unwrap();
        let points = p
            .system
            .iter()
            .filter(|b| matches!(b, bt::SystemContentBlock::CachePoint(_)))
            .count()
            + p.tool_config.as_ref().map_or(0, |t| {
                t.tools
                    .iter()
                    .filter(|t| matches!(t, bt::Tool::CachePoint(_)))
                    .count()
            })
            + p.messages
                .iter()
                .flat_map(|m| m.content.iter())
                .filter(|c| matches!(c, bt::ContentBlock::CachePoint(_)))
                .count();
        match m.bedrock_family() {
            Some(govrun_provider::BedrockFamily::Claude) => assert!(points > 0, "{}", m.id),
            Some(_) => {
                assert_eq!(points, 0, "{}", m.id);
                // Nothing in additionalModelRequestFields either.
                let mut r = full_request();
                r.effort = Some(Effort::High);
                assert!(
                    converse_parts(m, &r).unwrap().additional.is_none(),
                    "{}",
                    m.id
                );
                checked += 1;
            }
            None => panic!("{}: no family", m.id),
        }
    }
    assert_eq!(checked, 27, "22 GPT and 5 Nova rows");
}

/// The availability check against a loopback stand-in for the control
/// plane: one signed GET per pick to the base model id, the four answers
/// mapped (available, not enabled with the vendor and region, no
/// permission, an error that lets the pick through), and the list for
/// `govrun models --live`.
#[tokio::test]
async fn the_control_plane_checks_the_base_model_signed() {
    use govrun_provider::Access;
    use govrun_provider::bedrock::ControlPlane;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let ok = json!({"modelId": "anthropic.claude-haiku-5-5", "agreementAvailability": {"status": "AVAILABLE"},
        "authorizationStatus": "AUTHORIZED", "entitlementAvailability": "AVAILABLE", "regionAvailability": "AVAILABLE"});
    let mut off = ok.clone();
    off["agreementAvailability"]["status"] = json!("NOT_AVAILABLE");
    Mock::given(method("GET"))
        .and(path(
            "/foundation-model-availability/anthropic.claude-haiku-5-5",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/foundation-model-availability/amazon.nova-pro-v1%3A0",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(off))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/foundation-model-availability/openai.gpt-6-luna"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header(
                    "x-amzn-ErrorType",
                    "AccessDeniedException:http://internal.amazon.com/",
                )
                .set_body_json(json!({"message": "not authorized"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/foundation-model-availability/amazon.nova-lite-v1%3A0",
        ))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/foundation-models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"modelSummaries": [
            {"modelId": "anthropic.claude-haiku-5-5", "inputModalities": ["TEXT"], "outputModalities": ["TEXT"]},
            {"modelId": "amazon.nova-pro-v1:0", "inputModalities": ["TEXT", "IMAGE"], "outputModalities": ["TEXT"]},
            {"modelId": "amazon.nova-2-multimodal-embeddings-v1:0", "inputModalities": ["TEXT"], "outputModalities": ["EMBEDDING"]},
            {"modelId": "meta.llama3-70b", "inputModalities": ["TEXT"], "outputModalities": ["TEXT"]}
        ]})))
        .mount(&server)
        .await;
    let cfg = BedrockConfig::new(REGION, None, None, false, UserEgressAllow::none()).unwrap();
    let cp = ControlPlane::with_credentials(&cfg, Some(server.uri()), creds()).unwrap();
    assert_eq!(
        cp.availability("us.anthropic.claude-haiku-5-5").await,
        Access::Available
    );
    assert_eq!(
        cp.availability("us.amazon.nova-pro-v1:0").await,
        Access::NotAvailable {
            vendor: "Amazon".into(),
            region: REGION.into()
        }
    );
    assert_eq!(
        cp.availability("global.openai.gpt-6-luna").await,
        Access::NoPermission
    );
    assert!(matches!(
        cp.availability("us.amazon.nova-lite-v1:0").await,
        Access::Unknown(_)
    ));
    let seen = server.received_requests().await.unwrap();
    assert!(seen.iter().all(|r| {
        let auth = r
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        auth.starts_with("AWS4-HMAC-SHA256")
            && auth.contains("/us-east-1/bedrock/aws4_request")
            && !auth.contains(SECRET)
    }));
    // The path carries the colon encoded, as the AWS SDKs send it.
    assert!(
        seen.iter()
            .any(|r| r.url.path() == "/foundation-model-availability/amazon.nova-pro-v1%3A0")
    );
    let live = cp.live().await.unwrap();
    let ids: Vec<(&str, &str)> = live
        .iter()
        .map(|m| (m.vendor.as_str(), m.id.as_str()))
        .collect();
    assert_eq!(
        ids,
        [
            ("Amazon", "amazon.nova-pro-v1:0"),
            ("Anthropic", "anthropic.claude-haiku-5-5")
        ]
    );
}

/// `govrun models --live` against a loopback fake of the control plane:
/// the account's models per vendor (text models of the three families only),
/// each with its availability and the catalog rows that call it, and the
/// console step under a vendor with a model that is not enabled.
#[tokio::test]
async fn models_live_lists_vendors_and_availability_from_the_fake() {
    use govrun_provider::bedrock::ControlPlane;
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let summary = |id: &str| json!({"modelId": id, "inputModalities": ["TEXT"], "outputModalities": ["TEXT"]});
    Mock::given(method("GET"))
        .and(path("/foundation-models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"modelSummaries": [
            summary("anthropic.claude-haiku-5-5"), summary("anthropic.claude-opus-5-5"),
            summary("openai.gpt-6-luna"), summary("openai.gpt-oss-20b-1:0"),
            summary("amazon.nova-micro-v1:0"), summary("meta.llama4-x"),
            {"modelId": "amazon.titan-embed-text-v2:0", "inputModalities": ["TEXT"], "outputModalities": ["EMBEDDING"]},
            {"modelId": "amazon.nova-micro-v1:0:128k", "inputModalities": ["TEXT"], "outputModalities": ["TEXT"],
             "inferenceTypesSupported": ["PROVISIONED"]}
        ]})))
        .mount(&server)
        .await;
    let answer = |agreement: &str| {
        json!({"agreementAvailability": {"status": agreement}, "authorizationStatus": "AUTHORIZED",
            "entitlementAvailability": "AVAILABLE", "regionAvailability": "AVAILABLE"})
    };
    for (id, a) in [
        ("anthropic.claude-opus-5-5", "NOT_AVAILABLE"),
        ("openai.gpt-6-luna", "NOT_AVAILABLE"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/foundation-model-availability/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer(a)))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/foundation-model-availability/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer("AVAILABLE")))
        .mount(&server)
        .await;
    let cfg = BedrockConfig::new(REGION, None, None, false, UserEgressAllow::none()).unwrap();
    let cp = ControlPlane::with_credentials(&cfg, Some(server.uri()), creds()).unwrap();
    let models = cp.live().await.unwrap();
    let lines = govrun_provider::access::live_lines(&models, &Catalog::bundled(), REGION);
    let text = lines.join("\n");
    assert_eq!(
        lines[0],
        "Bedrock models for this account · us-east-1 · 5 found"
    );
    // Vendors in order, each heading once.
    let at = |s: &str| {
        lines
            .iter()
            .position(|l| l == s)
            .unwrap_or_else(|| panic!("{s}: {text}"))
    };
    assert!(
        at("Amazon") < at("Anthropic") && at("Anthropic") < at("OpenAI"),
        "{text}"
    );
    let line = |id: &str| {
        lines
            .iter()
            .find(|l| l.trim_start().starts_with(id))
            .cloned()
            .unwrap()
    };
    assert!(line("anthropic.claude-haiku-5-5").contains("available"));
    assert!(
        line("anthropic.claude-haiku-5-5")
            .contains("global.anthropic.claude-haiku-5-5, us.anthropic.claude-haiku-5-5")
    );
    assert!(line("anthropic.claude-opus-5-5").contains("not enabled"));
    assert!(line("openai.gpt-oss-20b-1:0").contains("openai.gpt-oss-20b-1:0"));
    assert!(line("amazon.nova-micro-v1:0").contains("us.amazon.nova-micro-v1:0"));
    assert!(
        text.contains(
            "not enabled: Bedrock console, Model access, enable Anthropic models in us-east-1"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "not enabled: Bedrock console, Model access, enable OpenAI models in us-east-1"
        ),
        "{text}"
    );
    assert!(!text.contains("enable Amazon models"), "{text}");
    assert!(!text.contains("llama") && !text.contains("titan"), "{text}");
    assert!(!text.contains("nova-micro-v1:0:128k"), "{text}");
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
async fn a_throttling_wait_is_announced_before_the_retry() {
    let replay = Replay::new(vec![
        error_response(429, "ThrottlingException", "Too many requests"),
        error_response(429, "ThrottlingException", "Too many requests"),
        ok_response(recorded_stream()),
    ]);
    let p = provider_on(&replay, None, UserEgressAllow::none()).unwrap();
    let mut sink = WaitSink::default();
    p.complete(&short_request(), &mut sink).await.unwrap();
    assert_eq!(sink.waits, vec![(1, 2), (2, 2)]);
    assert_eq!(replay.sent().len(), 3);
}
