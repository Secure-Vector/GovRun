//! Images in, governed: attachments (`@image`, a confirmed bare path,
//! Ctrl+V) and image reads, end to end through the harness with a
//! scripted provider. No network, no real clipboard.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use govrun_agent::images::ImageConfig;
use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind};
use govrun_native::pane::{Item, PaneAction};
use govrun_native::{Finish, HarnessArgs, ProviderFactory, Setup};
use govrun_provider::{
    Block, ModelInfo, Provider, ProviderError, Request, Response, StopReason, StreamEvent,
    StreamSink, Usage,
};
use serde_json::{Value, json};

/// A 2x2 png.
const PNG: [u8; 73] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xfd, 0xd4, 0x9a,
    0x73, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x44, 0x0c, 0x10, 0x0a, 0x00, 0x1f, 0xee, 0x03, 0xfd, 0x8b, 0x5f, 0x14, 0xd4, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

type Seen = Arc<Mutex<Vec<Request>>>;

/// Answers from a script, then `done`, and keeps every request it saw.
struct Scripted {
    model: ModelInfo,
    script: Arc<Mutex<VecDeque<Response>>>,
    seen: Seen,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn model(&self) -> &ModelInfo {
        &self.model
    }

    async fn complete(
        &self,
        req: &Request,
        sink: &mut dyn StreamSink,
    ) -> Result<Response, ProviderError> {
        if req.tools.is_empty() {
            return Ok(text(
                r#"{"goal":"g","done":["x"],"in_progress":[],"decisions":[],"files_touched":[],"open_items":[],"verified_commands":[]}"#,
            ));
        }
        self.seen.lock().unwrap().push(req.clone());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text("done"));
        for b in &next.blocks {
            if let Block::Text(s) = b {
                sink.event(StreamEvent::TextDelta(s.clone()));
            }
        }
        sink.event(StreamEvent::Done(next.usage));
        Ok(next)
    }
}

fn usage() -> Usage {
    Usage {
        input: 120,
        output: 10,
        cache_read: 0,
        cache_write: 0,
    }
}

fn text(s: &str) -> Response {
    Response {
        usage_reported: true,
        blocks: vec![Block::Text(s.to_string())],
        stop: StopReason::EndTurn,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

fn tools(calls: &[(&str, &str, Value)]) -> Response {
    let mut blocks = vec![Block::Text("Looking.".to_string())];
    for (id, name, input) in calls {
        blocks.push(Block::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
    }
    Response {
        usage_reported: true,
        blocks,
        stop: StopReason::ToolUse,
        usage: usage(),
        model: "claude-sonnet-5".to_string(),
    }
}

/// The provider factory: every model served says `vision`.
fn factory(script: Vec<Response>, vision: bool, seen: Seen) -> ProviderFactory {
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    Arc::new(move |info: &ModelInfo| {
        let mut model = info.clone();
        model.vision = vision;
        Ok(Arc::new(Scripted {
            model,
            script: script.clone(),
            seen: seen.clone(),
        }) as Arc<dyn Provider>)
    })
}

struct Rig {
    dir: tempfile::TempDir,
    ws: std::path::PathBuf,
    audit: LocalAudit,
    seen: Seen,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    std::fs::write(ws.join("shot.png"), PNG).unwrap();
    std::fs::write(ws.join("second.png"), PNG).unwrap();
    let audit = LocalAudit::open(dir.path().join("audit")).unwrap();
    Rig {
        dir,
        ws,
        audit,
        seen: Arc::default(),
    }
}

fn setup(r: &Rig, script: Vec<Response>, vision: bool, images: ImageConfig) -> Setup {
    Setup {
        args: HarnessArgs {
            cwd: r.ws.clone(),
            ..HarnessArgs::default()
        },
        audit: r.audit.clone(),
        providers: factory(script, vision, r.seen.clone()),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        standalone: true,
        color: false,
        mascot: false,
        animate: false,
        launcher: false,
        version: "0.1.0".to_string(),
        sink: None,
        summary_timeout: govrun_native::wiring::SUMMARY_TIMEOUT,
        opening_note: None,
        grow: None,
        budget: Some(Default::default()),
        limit_wait: Some(Default::default()),
        idle_limit: Some(None),
        remote: None,
        remote_channel: None,
        decisions: None,
        user_config: Some(r.ws.parent().unwrap().join("config.toml")),
        images: Some(images),
        notifier: None,
    }
}

fn wait() -> Duration {
    Duration::from_secs(20)
}

/// Image blocks in the request's messages.
fn images_in(req: &Request) -> usize {
    req.messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter(|b| matches!(b, Block::Image(_)))
        .count()
}

/// The audit's `image` rows: (source, path, bytes, sha256, media type).
fn image_rows(events: &[Event]) -> Vec<(String, String, u64, String, String)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Image {
                source,
                path,
                bytes,
                sha256,
                media_type,
            } => Some((
                source.clone(),
                path.clone(),
                *bytes,
                sha256.clone(),
                media_type.clone(),
            )),
            _ => None,
        })
        .collect()
}

fn infos(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Info(s) => Some(s.clone()),
            Item::Note(_, s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

fn sha(bytes: &[u8]) -> String {
    govrun_provider::images::sha256_hex(bytes)
}

#[test]
fn at_image_attaches_and_the_chip_shows_size_and_tokens() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(
        &r,
        vec![text("A red square.")],
        true,
        ImageConfig::default(),
    ))
    .unwrap();
    // `@image` alone: the chip waits above the input, nothing is sent.
    h.act(PaneAction::Submit("@image shot.png".into()));
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1, "{:?}", infos(&h.pane.items));
    let label = h.pane.chips[0].label();
    assert!(label.contains("shot.png · 73 B · ~1 tok"), "{label}");
    let line = govrun_native::full::chips_line(&h.pane, 80).unwrap();
    assert!(line.contains("shot.png · 73 B"), "{line}");
    assert!(r.seen.lock().unwrap().is_empty());
    // The message goes with it; the chip is gone.
    h.act(PaneAction::Submit("what is in it".into()));
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(images_in(&seen[0]), 1);
    let last = seen[0].messages.last().unwrap();
    assert!(matches!(&last.blocks[0], Block::Text(t) if t == "what is in it"));
    assert!(matches!(&last.blocks[1], Block::Image(_)));
    let events = h.finish(Finish::Completed);
    let rows = image_rows(&events);
    assert_eq!(
        rows,
        vec![(
            "user".to_string(),
            "shot.png".to_string(),
            73,
            sha(&PNG),
            "image/png".to_string()
        )]
    );
    // Backspace on an empty input takes a chip off.
    let r2 = rig();
    let mut h = govrun_native::prepare(setup(&r2, vec![], true, ImageConfig::default())).unwrap();
    h.act(PaneAction::Submit("@image shot.png".into()));
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1);
    let bs = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Backspace,
        crossterm::event::KeyModifiers::NONE,
    );
    h.pane.on_key(bs);
    assert!(h.pane.chips.is_empty());
    // A bare path sent alone is offered first; Enter again attaches it.
    h.pane.input = "shot.png".into();
    let enter = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(h.pane.on_key(enter), PaneAction::None);
    assert_eq!(
        h.pane.hint.as_deref(),
        Some("attach shot.png? Enter yes · Esc keeps it as text")
    );
    h.pane.input = "shot.png".into();
    let a = h.pane.on_key(enter);
    assert!(matches!(a, PaneAction::Attach(_)), "{a:?}");
    h.act(a);
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1);
    h.finish(Finish::Completed);
}

#[test]
fn an_image_outside_the_start_folder_asks_once() {
    let r = rig();
    let outside = r.dir.path().join("elsewhere.png");
    std::fs::write(&outside, PNG).unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![], true, ImageConfig::default())).unwrap();
    let said = format!("@image {}", outside.display());
    h.act(PaneAction::Submit(said.clone()));
    h.settle(wait());
    let ask = h.pane.ask.clone().expect("an ask");
    assert_eq!(ask.ask_id, govrun_native::attach::ATTACH_ASK);
    assert!(ask.summary.contains("elsewhere.png"), "{}", ask.summary);
    assert!(h.pane.chips.is_empty());
    h.answer(&ask.ask_id, true);
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1);
    // The same path again: no second ask.
    h.act(PaneAction::Submit(said));
    h.settle(wait());
    assert!(h.pane.ask.is_none());
    assert_eq!(h.pane.chips.len(), 2);
    // Denied: not attached.
    let other = r.dir.path().join("other.png");
    std::fs::write(&other, PNG).unwrap();
    h.act(PaneAction::Submit(format!("@image {}", other.display())));
    h.settle(wait());
    h.answer(govrun_native::attach::ATTACH_ASK, false);
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 2);
    h.finish(Finish::Completed);
}

#[test]
fn a_text_only_model_refuses_an_attachment_with_the_model_line() {
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], false, ImageConfig::default())).unwrap();
    let model = h.pane.info.model.clone();
    h.act(PaneAction::Submit("@image shot.png".into()));
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    let want = format!("{model} does not take images · /model picks one that does");
    assert!(
        infos(&h.pane.items).iter().any(|l| l.contains(&want)),
        "{:?}",
        infos(&h.pane.items)
    );
    h.finish(Finish::Completed);
}

#[test]
fn an_image_read_from_the_repo_is_fenced_as_untrusted_and_audited() {
    let r = rig();
    let script = vec![
        tools(&[("c1", "read", json!({ "path": "shot.png" }))]),
        text("A red square."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true, ImageConfig::default())).unwrap();
    h.act(PaneAction::Submit("look at the screenshot".into()));
    h.settle(wait());
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    let last = seen[1].messages.last().unwrap();
    let Block::ToolResult { content, .. } = &last.blocks[0] else {
        panic!("{:?}", last.blocks);
    };
    assert!(
        content.starts_with(&format!(
            "{}\n{}",
            govrun_govern::floor::UNTRUSTED_MARK,
            govrun_agent::untrusted::IMAGE_OPEN
        )),
        "{content}"
    );
    assert!(content.contains("image: png"), "{content}");
    assert!(matches!(last.blocks.last(), Some(Block::Image(_))));
    // The governance row carries `img`.
    assert!(
        h.pane
            .items
            .iter()
            .any(|i| matches!(i, Item::Tool(t) if t.tool == "read" && t.image))
    );
    let events = h.finish(Finish::Completed);
    let rows = image_rows(&events);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "agent");
    assert_eq!(rows[0].1, "shot.png");
    assert_eq!(rows[0].3, sha(&PNG));
    assert!(
        govrun_core::calls(&events)
            .iter()
            .any(|c| c.tool == "read" && c.image)
    );
}

#[test]
fn images_over_the_held_limit_give_way_oldest_first() {
    let r = rig();
    let cfg = ImageConfig {
        per_turn: 1,
        ..ImageConfig::default()
    };
    let script = vec![
        tools(&[
            ("c1", "read", json!({ "path": "shot.png" })),
            ("c2", "read", json!({ "path": "second.png" })),
        ]),
        text("Seen."),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true, cfg)).unwrap();
    // A second chip over the per-turn limit is refused at once.
    h.act(PaneAction::Submit(
        "@image shot.png @image second.png".into(),
    ));
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1);
    assert!(
        h.pane
            .notices
            .iter()
            .any(|n| n.text.contains("over the limit of 1 images held"))
    );
    h.pane.chips.clear();
    h.act(PaneAction::Submit("read both".into()));
    h.settle(wait());
    let seen = r.seen.lock().unwrap().clone();
    // One held at once: the newest is sent, the older one gives way to a
    // one-line placeholder.
    assert_eq!(images_in(&seen[1]), 1, "one image held");
    let texts: Vec<&String> = seen[1]
        .messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            Block::Text(t) => Some(t),
            _ => None,
        })
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| *t == "[image dropped to make room: shot.png]"),
        "{texts:?}"
    );
    let events = h.finish(Finish::Completed);
    assert_eq!(image_rows(&events).len(), 2);
}

/// A clipboard with no image reader (and no programs).
struct NoClip;

impl govrun_native::copy::ClipboardIo for NoClip {
    fn exists(&mut self, _: &str) -> bool {
        false
    }
    fn run(&mut self, _: &[&str], _: &str) -> bool {
        false
    }
    fn terminal(&mut self, _: &str) -> bool {
        false
    }
}

#[test]
fn clipboard_failure_is_a_notice_not_a_block() {
    let r = rig();
    let mut h =
        govrun_native::prepare(setup(&r, vec![text("ok")], true, ImageConfig::default())).unwrap();
    h.clipboard = Some(Box::new(NoClip));
    h.act(PaneAction::PasteImage);
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    assert!(
        h.pane
            .notices
            .iter()
            .any(|n| n.text.starts_with("no image pasted: ")),
        "{:?}",
        h.pane.notices
    );
    assert!(h.pane.ask.is_none() && !h.pane.running);
    // The input still works.
    h.act(PaneAction::Submit("hello".into()));
    h.settle(wait());
    assert_eq!(r.seen.lock().unwrap().len(), 1);
    h.finish(Finish::Completed);
}

#[test]
fn images_disabled_in_user_config_turns_off_attach_and_image_reads() {
    // The user config's `[images]` reads as the harness takes it.
    let c =
        govrun_core::config::user_images_from("[images]\nenabled = false\nper_turn = 2\n").unwrap();
    let cfg = ImageConfig::from(&c);
    assert!(!cfg.enabled);
    assert_eq!((cfg.per_turn, cfg.per_session), (2, 20));
    assert!(govrun_core::config::user_images_from("[images]\nnope = 1\n").is_err());

    let r = rig();
    let script = vec![
        tools(&[("c1", "read", json!({ "path": "shot.png" }))]),
        text("ok"),
    ];
    let mut h = govrun_native::prepare(setup(&r, script, true, cfg)).unwrap();
    h.act(PaneAction::Submit("@image shot.png".into()));
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    assert!(
        infos(&h.pane.items)
            .iter()
            .any(|l| l.contains("images are off in the user config")),
        "{:?}",
        infos(&h.pane.items)
    );
    h.act(PaneAction::Submit("read it".into()));
    h.settle(wait());
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(images_in(&seen[1]), 0);
    let last = seen[1].messages.last().unwrap();
    assert!(
        matches!(&last.blocks[0], Block::ToolResult { content, .. } if content.contains("images are off in the user config")),
        "{:?}",
        last.blocks
    );
    let events = h.finish(Finish::Completed);
    assert!(image_rows(&events).is_empty());
}

/// A clipboard holding the test png.
#[cfg(unix)]
struct PngClip;

#[cfg(unix)]
impl govrun_native::copy::ClipboardIo for PngClip {
    fn exists(&mut self, _: &str) -> bool {
        false
    }
    fn run(&mut self, _: &[&str], _: &str) -> bool {
        false
    }
    fn terminal(&mut self, _: &str) -> bool {
        false
    }
    fn read_image(&mut self, _: &str) -> Result<Vec<u8>, String> {
        Ok(PNG.to_vec())
    }
}

#[cfg(unix)]
#[test]
fn a_pasted_image_is_private_and_never_follows_a_symlink() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let r = rig();
    let mut h = govrun_native::prepare(setup(&r, vec![], true, ImageConfig::default())).unwrap();
    h.clipboard = Some(Box::new(PngClip));
    h.act(PaneAction::PasteImage);
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 1, "{:?}", h.pane.notices);
    let images = r.ws.join(".govrun").join("images");
    let file = images.join(h.task_id.to_string()).join("1.png");
    assert_eq!(std::fs::read(&file).unwrap(), PNG);
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&images), 0o700);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    assert_eq!(
        std::fs::read_to_string(images.join(".gitignore")).unwrap(),
        "*\n"
    );
    // The reader came back: a second paste works.
    h.act(PaneAction::PasteImage);
    h.settle(wait());
    assert_eq!(h.pane.chips.len(), 2);
    h.finish(Finish::Completed);

    // `.govrun/images` planted as a link: nothing is written through it.
    let r = rig();
    let elsewhere = r.dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::create_dir_all(r.ws.join(".govrun")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, r.ws.join(".govrun").join("images")).unwrap();
    let mut h = govrun_native::prepare(setup(&r, vec![], true, ImageConfig::default())).unwrap();
    h.clipboard = Some(Box::new(PngClip));
    h.act(PaneAction::PasteImage);
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    assert!(
        h.pane
            .notices
            .iter()
            .any(|n| n.text.starts_with("no image pasted: ") && n.text.contains("link")),
        "{:?}",
        h.pane.notices
    );
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    h.finish(Finish::Completed);
}

#[cfg(unix)]
#[test]
fn a_fifo_or_oversized_file_is_refused_without_reading() {
    use govrun_native::attach::{FILE_MAX, read_capped};
    let r = rig();
    // A FIFO: refused from the handle; the open does not wait for a writer.
    let fifo = r.ws.join("pipe.png");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let started = std::time::Instant::now();
    assert_eq!(read_capped(&fifo), Err("not a regular file".to_string()));
    // A blocking open would never return: the bound is a hang guard.
    assert!(started.elapsed() < Duration::from_secs(15));
    // A sparse file over the cap: refused by its size, never read.
    let big = r.ws.join("big.png");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(FILE_MAX + 1)
        .unwrap();
    assert!(read_capped(&big).unwrap_err().starts_with("over "));
    // A folder is not a file.
    assert_eq!(read_capped(&r.ws), Err("not a regular file".to_string()));
    // Through the harness: a notice, no chip, nothing hangs.
    let mut h = govrun_native::prepare(setup(&r, vec![], true, ImageConfig::default())).unwrap();
    h.act(PaneAction::Submit("@image pipe.png".into()));
    h.settle(wait());
    assert!(h.pane.chips.is_empty());
    assert!(
        infos(&h.pane.items)
            .iter()
            .any(|l| l.contains("pipe.png: not a regular file")),
        "{:?}",
        infos(&h.pane.items)
    );
    h.finish(Finish::Completed);
}
