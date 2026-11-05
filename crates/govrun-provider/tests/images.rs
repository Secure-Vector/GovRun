//! Image blocks on every wire: Anthropic, OpenAI (chat and responses),
//! Gemini, Bedrock Converse (with the `bedrock` feature) and Ollama.

use std::sync::Arc;

use govrun_provider::{
    Block, Catalog, Image, ImageMedia, Message, Request, Role, anthropic, images, ollama, openai,
};
use serde_json::json;

fn image() -> Image {
    Image {
        media: ImageMedia::Png,
        data: Arc::new(b"\x89PNG\r\n\x1a\nfake".to_vec()),
    }
}

/// A tool result followed by its image, as the agent renders a read of a
/// png, then a user message with text and an attachment.
fn request() -> Request {
    Request {
        messages: vec![
            Message::user_text("look"),
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolUse {
                    id: "c1".into(),
                    name: "read".into(),
                    input: json!({"path": "bug.png"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![
                    Block::ToolResult {
                        tool_use_id: "c1".into(),
                        content: "image below".into(),
                        is_error: false,
                    },
                    Block::Text("and this one".into()),
                    Block::Image(image()),
                ],
            },
        ],
        ..Default::default()
    }
}

#[test]
fn image_blocks_serialise_for_anthropic_openai_gemini_and_bedrock() {
    let catalog = Catalog::bundled();
    let b64 = image().base64();

    // Anthropic: an `image` block with a base64 source, after the result.
    let m = catalog.get("claude-sonnet-5-5").cloned().expect("bundled");
    let body = anthropic::request_body(&m, &request());
    let content = &body["messages"][2]["content"];
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["source"]["type"], "base64");
    assert_eq!(content[2]["source"]["media_type"], "image/png");
    assert_eq!(content[2]["source"]["data"], b64.as_str());

    // OpenAI chat: the tool message, then a user message with parts.
    let m = catalog.get("gpt-5").cloned().expect("bundled");
    let body = openai::request_body(&m, &request());
    let msgs = body["messages"].as_array().unwrap();
    let tool = msgs.iter().position(|x| x["role"] == "tool").unwrap();
    let user = &msgs[tool + 1];
    assert_eq!(user["role"], "user");
    assert_eq!(user["content"][0]["type"], "text");
    assert_eq!(user["content"][1]["type"], "image_url");
    assert_eq!(
        user["content"][1]["image_url"]["url"],
        format!("data:image/png;base64,{b64}")
    );
    // OpenAI responses: `input_image` with the data URL.
    let part = openai::responses_image_part(&image());
    assert_eq!(part["type"], "input_image");
    assert!(
        part["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );

    // Gemini: an `inline_data` part.
    let part = images::gemini_part(&image());
    assert_eq!(part["inline_data"]["mime_type"], "image/png");
    assert_eq!(part["inline_data"]["data"], b64.as_str());

    // Ollama: the `images` field, only for a model that lists vision.
    let mut m = ollama::runtime_model("llava:7b", 8192, "http://127.0.0.1:11434");
    m.vision = true;
    let body = ollama::request_body(&m, &request(), true);
    let last = body["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["images"][0], b64.as_str());
    m.vision = false;
    let body = ollama::request_body(&m, &request(), true);
    assert!(body.to_string().find("images").is_none());

    // The block round-trips through serde with base64 bytes.
    let text = serde_json::to_string(&Block::Image(image())).unwrap();
    assert!(text.contains(&b64));
    let back: Block = serde_json::from_str(&text).unwrap();
    assert_eq!(back, Block::Image(image()));

    // Bedrock Converse: an `image` block with its format and raw bytes.
    #[cfg(feature = "bedrock")]
    {
        use aws_sdk_bedrockruntime::types as bt;
        let m = catalog
            .get("us.anthropic.claude-haiku-4-5-20251001-v1:0")
            .cloned()
            .expect("bundled");
        let mut req = request();
        req.tools = vec![govrun_provider::ToolSpec {
            name: "read".into(),
            description: "read a file".into(),
            input_schema: json!({"type": "object"}),
            cache: false,
        }];
        let p = govrun_provider::bedrock::converse_parts(&m, &req).unwrap();
        let last = p.messages.last().unwrap();
        let bt::ContentBlock::Image(img) = &last.content[2] else {
            panic!("{:?}", last.content);
        };
        assert_eq!(img.format, bt::ImageFormat::Png);
        let bt::ImageSource::Bytes(bytes) = img.source.as_ref().unwrap() else {
            panic!("not bytes");
        };
        assert_eq!(bytes.as_ref(), image().data.as_slice());
    }
}
