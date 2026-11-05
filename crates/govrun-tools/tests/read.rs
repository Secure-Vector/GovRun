mod common;

use common::{call, setup, toolbox_with, write};
use govrun_tools::{Limits, ToolError};
use serde_json::json;

#[tokio::test]
async fn small_file_is_numbered() {
    let (dir, tb) = setup();
    write(dir.path(), "a.txt", "one\ntwo\nthree\n");
    let out = tb
        .run(&call("read", json!({"path": "a.txt"})))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "file: a.txt, lines: 1-3, total: 3\n1│one\n2│two\n3│three\n"
    );
    assert_eq!(out.summary, "read a.txt 1-3 of 3");
    assert_eq!(out.bytes, out.text.len());
}

#[tokio::test]
async fn gutter_width_follows_the_largest_number() {
    let (dir, tb) = setup();
    let body: String = (1..=12).map(|i| format!("l{i}\n")).collect();
    write(dir.path(), "a.txt", &body);
    let out = tb
        .run(&call("read", json!({"path": "a.txt"})))
        .await
        .unwrap();
    assert!(out.text.contains("\n 1│l1\n"));
    assert!(out.text.contains("12│l12\n"));
}

#[tokio::test]
async fn long_file_returns_outline_and_first_window() {
    let (dir, tb) = setup();
    let mut src = String::new();
    for i in 0..300 {
        src.push_str(&format!("fn f{i}() {{\n    let x = {i};\n}}\n"));
    }
    write(dir.path(), "big.rs", &src);
    let out = tb
        .run(&call("read", json!({"path": "big.rs"})))
        .await
        .unwrap();
    assert!(
        out.text
            .starts_with("file: big.rs, lines: 1-200, total: 900, bytes: "),
        "{}",
        &out.text[..400]
    );
    assert!(
        out.text
            .contains("symbols[120]{kind,lines,name}:\n  fn,1-3,f0\n")
    );
    assert!(out.text.contains("more: 180\n"));
    assert!(out.text.contains("200│"));
    assert!(!out.text.contains("201│"));
    assert_eq!(out.summary, "read big.rs (outline) 1-200 of 900");
}

#[tokio::test]
async fn range_is_honoured() {
    let (dir, tb) = setup();
    let body: String = (1..=1000).map(|i| format!("line {i}\n")).collect();
    write(dir.path(), "log.txt", &body);
    let out = tb
        .run(&call(
            "read",
            json!({"path": "log.txt", "start": 500, "end": 502}),
        ))
        .await
        .unwrap();
    assert_eq!(
        out.text,
        "file: log.txt, lines: 500-502, total: 1000\n500│line 500\n501│line 501\n502│line 502\n"
    );
    assert_eq!(out.summary, "read log.txt 500-502 of 1000");
    let past = tb
        .run(&call("read", json!({"path": "log.txt", "start": 2000})))
        .await;
    assert!(matches!(past, Err(ToolError::BadInput(_))));
}

#[tokio::test]
async fn binary_file_is_not_shown() {
    let (dir, tb) = setup();
    std::fs::write(dir.path().join("b.bin"), [1u8, 0, 2, 3]).unwrap();
    let out = tb
        .run(&call("read", json!({"path": "b.bin"})))
        .await
        .unwrap();
    assert_eq!(out.text, "file: b.bin, binary: true, bytes: 4");
}

#[tokio::test]
async fn utf8_is_never_split() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        read_max_bytes: 64,
        ..Limits::default()
    };
    let (tb, _) = toolbox_with(dir.path(), limits);
    // One long line of multi-byte characters, larger than the cap.
    write(dir.path(), "u.txt", &"é漢🙂".repeat(40));
    let out = tb
        .run(&call(
            "read",
            json!({"path": "u.txt", "start": 1, "end": 1}),
        ))
        .await
        .unwrap();
    assert!(!out.text.contains('\u{FFFD}'));
    let (head, body) = out.text.split_once('\n').unwrap();
    assert_eq!(head, "file: u.txt, lines: 1-1, total: 1");
    assert!(body.starts_with("1│é漢🙂"));
    assert!(body.len() <= 64 + 1);
}

#[tokio::test]
async fn missing_file_and_escape() {
    let (_dir, tb) = setup();
    let r = tb.run(&call("read", json!({"path": "nope.txt"}))).await;
    assert!(matches!(r, Err(ToolError::NotFound(_))));
    let r = tb.run(&call("read", json!({"path": "../x"}))).await;
    assert!(matches!(r, Err(ToolError::Fence(_))));
    let r = tb
        .run(&call("read", json!({"path": "a", "extra": 1})))
        .await;
    assert!(matches!(r, Err(ToolError::BadInput(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn fifo_is_refused() {
    let (dir, tb) = setup();
    let fifo = dir.path().join("pipe");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let r = tb.run(&call("read", json!({"path": "pipe"}))).await;
    assert!(matches!(r, Err(ToolError::BadInput(m)) if m.contains("not a regular file")));
}

#[tokio::test]
async fn read_resolves_a_flat_spill_key_through_find() {
    let (dir, tb) = setup();
    // The file lives in a session folder; the stub (or the model) names
    // the flat path.
    let key = "a76d86216b74ad79";
    write(
        dir.path(),
        &format!(".govrun/spill/s-1/{key}.txt"),
        "spilled one\nspilled two\n",
    );
    let flat = format!(".govrun/spill/{key}.txt");
    let out = tb.run(&call("read", json!({"path": flat}))).await.unwrap();
    assert!(out.text.contains("2│spilled two"), "{}", out.text);
    // The intent names the file that is read, so the gate and the audit
    // see the real path.
    let intent = tb.intent(&call("read", json!({"path": flat}))).unwrap();
    assert!(
        intent.paths[0].ends_with(format!("s-1/{key}.txt")),
        "{:?}",
        intent.paths
    );
    assert!(intent.summary.contains(&format!("s-1/{key}.txt")));
    // A wrong session folder resolves the same way.
    let other = format!(".govrun/spill/s-9/{key}.txt");
    let out = tb.run(&call("read", json!({"path": other}))).await.unwrap();
    assert!(out.text.contains("spilled one"));
    // A key no folder holds, or a name that is not a key, stays not found.
    let r = tb
        .run(&call(
            "read",
            json!({"path": ".govrun/spill/0123456789abcdef.txt"}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::NotFound(_))));
    let r = tb
        .run(&call("read", json!({"path": ".govrun/spill/notes.txt"})))
        .await;
    assert!(matches!(r, Err(ToolError::NotFound(_))));
}

#[tokio::test]
async fn a_spill_path_that_climbs_or_nests_never_resolves() {
    let (dir, tb) = setup();
    let key = "a76d86216b74ad79";
    write(
        dir.path(),
        &format!(".govrun/spill/s-1/{key}.txt"),
        "spilled\n",
    );
    // Out of the spill folder and back into another: not a spill path.
    let r = tb
        .run(&call(
            "read",
            json!({"path": format!(".govrun/spill/../x/{key}.txt")}),
        ))
        .await;
    assert!(
        matches!(r, Err(ToolError::NotFound(_) | ToolError::Fence(_))),
        "{r:?}"
    );
    // Deeper than one session folder: not a spill path either.
    let r = tb
        .run(&call(
            "read",
            json!({"path": format!(".govrun/spill/a/b/{key}.txt")}),
        ))
        .await;
    assert!(
        matches!(r, Err(ToolError::NotFound(_) | ToolError::Fence(_))),
        "{r:?}"
    );
    // Climbing out of the workspace is refused by the fence.
    let r = tb
        .run(&call(
            "read",
            json!({"path": format!(".govrun/spill/../../../{key}.txt")}),
        ))
        .await;
    assert!(matches!(r, Err(ToolError::Fence(_))), "{r:?}");
}

#[tokio::test]
async fn read_returns_an_image_block_on_a_vision_model_and_text_otherwise() {
    use govrun_tools::images::ImageMode;
    // A 2x2 png, written as bytes.
    let png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xfd,
        0xd4, 0x9a, 0x73, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x44, 0x0c, 0x10, 0x0a, 0x00, 0x1f, 0xee, 0x03, 0xfd, 0x8b, 0x5f, 0x14,
        0xd4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let (dir, tb) = setup();
    std::fs::write(dir.path().join("shot.png"), png).unwrap();
    let read = || call("read", json!({"path": "shot.png"}));

    // A model that takes images: the image, with a line naming it.
    tb.image_reads().set(ImageMode::Vision, "claude-sonnet-5");
    let out = tb.run(&read()).await.unwrap();
    let img = out.image.as_ref().expect("an image");
    assert_eq!(img.prepared.image.media, govrun_provider::ImageMedia::Png);
    assert_eq!(img.prepared.image.data.as_slice(), png);
    assert_eq!((img.prepared.width, img.prepared.height), (2, 2));
    assert!(
        out.text
            .starts_with("file: shot.png, image: png, size: 2x2"),
        "{}",
        out.text
    );
    assert_eq!(out.summary, "read shot.png (png image, 2x2)");

    // A text-only model: one line, no image.
    tb.image_reads().set(ImageMode::TextOnly, "deepseek-v4-pro");
    let out = tb.run(&read()).await.unwrap();
    assert!(out.image.is_none());
    assert_eq!(
        out.text,
        "shot.png is a png image, not sent: deepseek-v4-pro does not take images · /model picks one that does"
    );

    // Images off in the user config: one line too.
    tb.image_reads().set(ImageMode::Off, "claude-sonnet-5");
    let out = tb.run(&read()).await.unwrap();
    assert!(out.image.is_none());
    assert!(
        out.text
            .ends_with("images are off in the user config ([images] enabled = false)")
    );

    // The bytes decide, not the name: a `.png` that is text reads as text.
    write(dir.path(), "fake.png", "not an image\n");
    tb.image_reads().set(ImageMode::Vision, "claude-sonnet-5");
    let out = tb
        .run(&call("read", json!({"path": "fake.png"})))
        .await
        .unwrap();
    assert!(out.image.is_none());
    assert!(out.text.contains("1│not an image"), "{}", out.text);
}
