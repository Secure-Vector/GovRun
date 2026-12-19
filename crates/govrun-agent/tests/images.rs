//! Images in the agent's context: the per-request cap, a switch to a
//! text-only model, and subagents. Scripted provider, no network.

mod common;

use std::sync::Arc;

use common::*;
use govrun_agent::images::StagedImage;
use govrun_context::{Budget, EntryImage, EntryKind, Layer};
use govrun_provider::images::{Caps, prepare};
use govrun_provider::{Block, Catalog, Request};
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// A 2x2 png.
const PNG: [u8; 73] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xfd, 0xd4, 0x9a,
    0x73, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x44, 0x0c, 0x10, 0x0a, 0x00, 0x1f, 0xee, 0x03, 0xfd, 0x8b, 0x5f, 0x14, 0xd4, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn blocks_of(req: &Request) -> Vec<&Block> {
    req.messages.iter().flat_map(|m| &m.blocks).collect()
}

fn images_in(req: &Request) -> usize {
    blocks_of(req)
        .into_iter()
        .filter(|b| matches!(b, Block::Image(_)))
        .count()
}

fn texts_in(req: &Request) -> Vec<String> {
    blocks_of(req)
        .into_iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.clone()),
            Block::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

fn image(name: &str, bytes: usize) -> EntryImage {
    EntryImage {
        name: name.to_string(),
        mime: "image/png".to_string(),
        data: Arc::new(vec![0u8; bytes]),
        tokens: 100,
        dropped: false,
        room: false,
    }
}

fn staged() -> StagedImage {
    StagedImage {
        path: "shot.png".to_string(),
        prepared: prepare(&PNG, Caps::default()).unwrap(),
    }
}

#[test]
fn old_images_give_way_to_a_per_request_cap() {
    // 25 small images, one per user turn: the newest 20 are sent.
    let mut l = ledger(Budget::default());
    for i in 0..25 {
        let id = l.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            format!("turn {i}"),
            None,
        );
        l.attach_images(id, vec![image(&format!("a{i}.png"), 1000)]);
    }
    let before = l.used_tokens();
    assert_eq!(l.cap_images(20_000_000, 20), 5);
    assert_eq!(
        before - l.used_tokens(),
        500,
        "dropped images free their tokens"
    );
    let msgs = govrun_agent::render::messages(&l.assemble());
    let req = Request {
        messages: msgs,
        ..Default::default()
    };
    assert_eq!(images_in(&req), 20);
    let texts = texts_in(&req);
    for i in 0..5 {
        assert!(
            texts.contains(&format!("[image a{i}.png not resent]")),
            "{texts:?}"
        );
    }
    assert!(!texts.iter().any(|t| t.contains("a5.png not resent")));
    // Bytes: three 8 MB images under a 20 MB cap keep the newest two.
    let mut l = ledger(Budget::default());
    for i in 0..3 {
        let id = l.push(
            Layer::RecentWindow,
            EntryKind::UserTurn,
            format!("big {i}"),
            None,
        );
        l.attach_images(id, vec![image(&format!("b{i}.png"), 8_000_000)]);
    }
    assert_eq!(l.cap_images(20_000_000, 20), 1);
    let req = Request {
        messages: govrun_agent::render::messages(&l.assemble()),
        ..Default::default()
    };
    assert_eq!(images_in(&req), 2);
    assert!(texts_in(&req).contains(&"[image b0.png not resent]".to_string()));
    // Again: nothing more to drop.
    assert_eq!(l.cap_images(20_000_000, 20), 0);
}

#[tokio::test]
async fn a_text_only_model_gets_no_image_blocks_after_a_switch() {
    let rig = Rig::new(vec![Ok(text("A red square."))]);
    let mut agent = rig.agent(Setup::default());
    assert!(agent.takes_images());
    agent.stage_images(vec![staged()]);
    agent.run_turn("what is this", go()).await.unwrap();
    assert_eq!(images_in(&rig.provider.requests()[0]), 1);

    // Switch to a model that takes no images: the image in the history
    // becomes one line, on any provider.
    let mut m = Catalog::bundled().get("claude-haiku-4-5").cloned().unwrap();
    m.vision = false;
    let text_only = FakeProvider::with_model(m, vec![Ok(text("ok"))]);
    agent
        .switch_model_with(text_only.clone(), "claude-haiku-4-5", None, None)
        .await
        .unwrap();
    assert!(!agent.takes_images());
    agent.run_turn("and now", go()).await.unwrap();
    let req = &text_only.requests()[0];
    assert_eq!(images_in(req), 0);
    assert!(
        texts_in(req)
            .iter()
            .any(|t| t == "[image shot.png not sent: this model takes no images]"),
        "{:?}",
        texts_in(req)
    );
}

#[tokio::test]
async fn subagents_get_the_text_only_read() {
    let rig = Rig::new(vec![
        Ok(tools("", &[("c1", "read", json!({ "path": "shot.png" }))])),
        Ok(text("done")),
    ]);
    std::fs::write(rig.ws.join("shot.png"), PNG).unwrap();
    // A subagent's agent (its log beside its parent's): its own toolbox's
    // `read` is never set to send images, whatever its model takes.
    let s = Setup::default();
    let deps = rig.deps(&s);
    let path = rig.dir.path().join("child.jsonl");
    let mut child = govrun_agent::Agent::from_deps_at(rig.config(), deps, &path).unwrap();
    assert!(child.takes_images(), "the model itself takes images");
    child.run_turn("look at shot.png", go()).await.unwrap();
    let reqs = rig.provider.requests();
    assert_eq!(images_in(&reqs[1]), 0);
    let results = last_user_results(&reqs[1]);
    assert!(results[0].1.contains("does not take images"), "{results:?}");
    assert_eq!(child.images_sent(), 0);
}

fn system_joined(req: &Request) -> String {
    req.system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn read_description(req: &Request) -> String {
    req.tools
        .iter()
        .find(|t| t.name == "read")
        .map(|t| t.description.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn the_read_spec_and_system_text_say_images_are_readable_on_a_vision_model() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    let mut agent = rig.agent(Setup::default());
    assert!(agent.takes_images());
    agent.run_turn("hi", go()).await.unwrap();
    let req = &rig.provider.requests()[0];
    assert!(
        read_description(req)
            .contains("Image files (png, jpeg, gif, webp) are returned as images you can see."),
        "{}",
        read_description(req)
    );
    assert!(system_joined(req).contains("You can see images: read an image file in the workspace"));
}

#[tokio::test]
async fn a_text_only_model_is_told_images_are_not_readable() {
    let mut m = Catalog::bundled().get("claude-haiku-4-5").cloned().unwrap();
    m.vision = false;
    let p = FakeProvider::with_model(m, vec![Ok(text("ok"))]);
    let rig = Rig::new(vec![]);
    let mut agent = rig.agent(Setup::default());
    agent
        .switch_model_with(p.clone(), "claude-haiku-4-5", None, None)
        .await
        .unwrap();
    agent.run_turn("hi", go()).await.unwrap();
    let req = &p.requests()[0];
    assert!(read_description(req).contains("Image files are not readable on this model."));
    assert!(!system_joined(req).contains("You can see images"));
}

#[tokio::test]
async fn a_long_turn_keeps_the_newest_images_and_drops_the_oldest() {
    // Seven screenshots in one turn under a cap of five held: each new
    // one is sent, and the oldest give way to a one-line placeholder.
    let mut script: Vec<_> = (0..7)
        .map(|i| {
            Ok(tools(
                "",
                &[(
                    leak(&format!("c{i}")),
                    "read",
                    json!({ "path": format!("s{i}.png") }),
                )],
            ))
        })
        .collect();
    script.push(Ok(text("done")));
    let rig = Rig::new(script);
    for i in 0..7 {
        std::fs::write(rig.ws.join(format!("s{i}.png")), PNG).unwrap();
    }
    let mut agent = rig.agent(Setup::default());
    assert_eq!(agent.image_config().per_turn, 5);
    agent.run_turn("watch the board", go()).await.unwrap();
    let reqs = rig.provider.requests();
    let last = reqs.last().unwrap();
    assert_eq!(images_in(last), 5);
    let texts = texts_in(last);
    for i in 0..2 {
        let want = format!("[image dropped to make room: s{i}.png]");
        assert!(texts.iter().any(|t| t == &want), "{want}: {texts:?}");
    }
    assert!(
        !texts.iter().any(|t| t.contains("image not sent")),
        "{texts:?}"
    );
    let bytes: usize = blocks_of(last)
        .into_iter()
        .filter_map(|b| match b {
            Block::Image(i) => Some(i.data.len()),
            _ => None,
        })
        .sum();
    assert!(bytes <= 5 * PNG.len(), "{bytes}");
    assert_eq!(agent.images_sent(), 7);
}
