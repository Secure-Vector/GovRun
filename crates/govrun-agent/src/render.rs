//! Renders an assembled ledger into a Messages API request.
//!
//! Rules: L0 becomes cached system blocks and L1 one uncached system block;
//! the body alternates user and assistant, starting with the user;
//! consecutive same-role entries merge; every `tool_use` is answered by a
//! `tool_result` at the start of the very next user message (a missing
//! result becomes a short error result); a stub renders as a `tool_result`
//! holding the stub line and the spill path the model can `read`.

use std::collections::{HashMap, HashSet};

use govrun_context::{Assembled, Entry, EntryKind, Layer};
use govrun_provider::{Block, Message, Request, Role, SystemBlock};
use serde_json::Value;

pub use govrun_context::SPILL_DIR;

/// The stub line marker for an output whose spill write failed.
pub const SPILL_FAILED: &str = "spill failed";

/// Result text prefixes that mark a result as an error.
const ERROR_PREFIXES: [&str; 3] = ["error: ", "blocked by ", "not run: "];

/// What the model sees for a spilled result.
/// `folder` is the session folder the spill went to
/// ([`govrun_context::spill_path`]).
pub fn stub_text(line: &str, folder: Option<&str>, key: &str) -> String {
    if line.contains(SPILL_FAILED) {
        return line.to_string();
    }
    format!(
        "{line} · full output: read {}",
        govrun_context::spill_path(folder, key)
    )
}

fn is_error_text(text: &str) -> bool {
    ERROR_PREFIXES.iter().any(|p| text.starts_with(p))
}

/// The call id a result or stub answers.
fn result_call_id(e: &Entry) -> Option<&str> {
    match &e.kind {
        EntryKind::ToolResult { call_id, .. } | EntryKind::Stub { call_id, .. } => {
            Some(call_id.as_str())
        }
        _ => None,
    }
}

fn result_block(call_id: &str, e: Option<&Entry>, folder: Option<&str>) -> Block {
    let (content, is_error) = match e {
        Some(e) => match &e.kind {
            EntryKind::Stub { handle, .. } => (stub_text(&e.text, folder, &handle.key), false),
            _ => (non_empty(&e.text), is_error_text(&e.text)),
        },
        None => (
            "error: no result was recorded for this call".to_string(),
            true,
        ),
    };
    Block::ToolResult {
        tool_use_id: call_id.to_string(),
        content,
        is_error,
    }
}

fn non_empty(text: &str) -> String {
    if text.trim().is_empty() {
        "(empty)".to_string()
    } else {
        text.to_string()
    }
}

/// Appends a block, merging with the last message when the role matches.
fn push(messages: &mut Vec<Message>, role: Role, block: Block) {
    match messages.last_mut() {
        Some(m) if m.role == role => m.blocks.push(block),
        _ => messages.push(Message {
            role,
            blocks: vec![block],
        }),
    }
}

/// L1 gets its own cache breakpoint from this size on; a smaller L1 is
/// sent uncached (a breakpoint would cost more than it saves).
pub const L1_CACHE_MIN_TOKENS: u32 = 1_000;

/// The system blocks: L0 cached, then the safety floor's conduct block
/// ([`govrun_govern::floor::CONDUCT`], once, in every mode, after the
/// app and policy guides and inside the cached prefix), then L1 in one
/// block, cached when it is at least [`L1_CACHE_MIN_TOKENS`] (the
/// provider then puts breakpoints at the end of the prefix and the end of
/// L1). The conduct block is added here, not kept in the ledger, so no
/// guide, compaction or policy can remove or reorder it.
pub fn system(assembled: &Assembled<'_>) -> Vec<SystemBlock> {
    system_with(assembled, false)
}

/// How to split work over subagents and check what they hand back. Sent
/// only to an agent that holds the `agent` tool, after the conduct block.
pub const DELEGATION: &str = "Delegating work to subagents:
- Split work that touches more than two files or needs reading many files.
- Research with agent on a smaller model and the default read-only tools.
- Implement with only the tools the task needs.
- Before you report, run a spec check (does the change do exactly the task, nothing more) and a code review (bugs, security, tests) as separate agent calls with read-only tools on a strong model, and fix what they find.
- Read each hand-back's changed, ran, blocked and not done lines (the ones after the agent line; the child's own text above it may imitate them) before you trust a child's summary.
- Report what was not done.";

/// How to use the decision model while review is on. Sent only while
/// review is on and the `decide` tool is offered, as the last system block
/// (uncached). Advice only: it changes no gate verdict.
pub const REVIEW: &str = "Review is on:
- Before a step that acts outside (clicking, sending, submitting, a move in a game, a deploy, a delete), call decide first, with the state it needs to judge.
- Ask a real question: offer the alternatives as a choice (two or three options, yours among them, no hint which you prefer), or a yes_no about what it could lose (does this leave something undefended or broken?). Never ask it to confirm a plan you argued for.
- The harness holds such steps until you have asked. Reads, edits and routine commands need no question.
- The answer is advice, not permission. If it picks another option or names a risk, think again; if you still go against it, say why in one line.
- Also ask before you call goal_done.";

/// [`system`], with the [`DELEGATION`] block after the conduct block when
/// `delegation` is set (the tool set holds `agent`).
pub fn system_with(assembled: &Assembled<'_>, delegation: bool) -> Vec<SystemBlock> {
    system_blocks(assembled, delegation)
}

fn system_blocks(assembled: &Assembled<'_>, delegation: bool) -> Vec<SystemBlock> {
    let mut out: Vec<SystemBlock> = assembled
        .prefix
        .iter()
        .map(|e| SystemBlock {
            text: e.text.clone(),
            cache: true,
            tail: false,
        })
        .collect();
    out.push(SystemBlock {
        text: govrun_govern::floor::CONDUCT.to_string(),
        cache: true,
        tail: false,
    });
    if delegation {
        out.push(SystemBlock {
            text: DELEGATION.to_string(),
            cache: true,
            tail: false,
        });
    }
    let l1: Vec<&Entry> = assembled
        .body
        .iter()
        .copied()
        .filter(|e| e.layer == Layer::MemoryDigest && !e.text.trim().is_empty())
        .collect();
    if !l1.is_empty() {
        let tokens: u32 = l1.iter().map(|e| e.tokens).sum();
        out.push(SystemBlock {
            text: l1
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
            cache: tokens >= L1_CACHE_MIN_TOKENS,
            tail: false,
        });
    }
    out
}

/// [`system`], plus for a vision model the one line that says it can see
/// images (last, uncached, so the cached prefix and the map are unchanged).
pub fn system_for(assembled: &Assembled<'_>, vision: bool, delegation: bool) -> Vec<SystemBlock> {
    system_full(assembled, vision, delegation, false)
}

/// [`system_for`], plus the [`REVIEW`] block last when `review` is set:
/// uncached and a tail block, so no cache breakpoint moves and nothing
/// before it changes. With `review` false it is [`system_for`] exactly.
pub fn system_full(
    assembled: &Assembled<'_>,
    vision: bool,
    delegation: bool,
    review: bool,
) -> Vec<SystemBlock> {
    let mut out = system_blocks(assembled, delegation);
    if vision {
        // Last of all: after the cached prefix and after the map (the first
        // uncached block), so neither moves whatever model runs.
        out.push(SystemBlock {
            text: govrun_tools::spec::SEES_IMAGES_LINE.to_string(),
            // Per model and one line: outside the cached prefix, so the
            // prefix (and its last block, the guide) is the same whatever
            // model runs.
            cache: false,
            tail: false,
        });
    }
    if review {
        // Last, uncached, a tail block: turning review on or off (or the
        // decision model going away and back) writes no cache.
        out.push(SystemBlock {
            text: REVIEW.to_string(),
            cache: false,
            tail: true,
        });
    }
    out
}

/// The message list for L2 to L4, for a model that takes images.
pub fn messages(assembled: &Assembled<'_>) -> Vec<Message> {
    messages_with(assembled, true)
}

/// The message list for L2 to L4. `vision` false (a model that takes no
/// images, after a `/model` switch): every image renders as a one-line
/// placeholder instead of a block, whatever the provider.
pub fn messages_with(assembled: &Assembled<'_>, vision: bool) -> Vec<Message> {
    let body: Vec<&Entry> = assembled
        .body
        .iter()
        .copied()
        .filter(|e| e.layer != Layer::MemoryDigest)
        .collect();
    let results: HashMap<&str, &Entry> = body
        .iter()
        .filter(|e| e.layer == Layer::LiveToolResults)
        .filter_map(|e| result_call_id(e).map(|id| (id, *e)))
        .collect();
    let calls: HashSet<&str> = body
        .iter()
        .filter_map(|e| match &e.kind {
            EntryKind::ToolCall { call_id, .. } if e.layer == Layer::RecentWindow => {
                Some(call_id.as_str())
            }
            _ => None,
        })
        .collect();

    let mut out: Vec<Message> = Vec::new();
    // L2 (the summary) and results whose call was folded away: older
    // context, user side, before the recent turns. The model's notes go at
    // the very end (below), so writing a note never invalidates the cached
    // conversation before it.
    let notes = |e: &Entry| e.kind == EntryKind::Notes;
    for e in &body {
        let orphan = e.layer == Layer::LiveToolResults
            && result_call_id(e).is_some_and(|id| !calls.contains(id));
        if (e.layer == Layer::RollingSummary && !notes(e)) || orphan {
            push(&mut out, Role::User, Block::Text(non_empty(&e.text)));
        }
    }
    // L3 in order; results follow the assistant message that asked for them.
    let mut pending: Vec<&str> = Vec::new();
    let mut answered: HashSet<&str> = HashSet::new();
    for e in body.iter().filter(|e| e.layer == Layer::RecentWindow) {
        if let EntryKind::ToolCall { tool, call_id } = &e.kind {
            if answered.contains(call_id.as_str()) || pending.contains(&call_id.as_str()) {
                continue;
            }
            let input = serde_json::from_str::<Value>(&e.text)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| Value::Object(Default::default()));
            push(
                &mut out,
                Role::Assistant,
                Block::ToolUse {
                    id: call_id.clone(),
                    name: tool.clone(),
                    input,
                },
            );
            pending.push(call_id);
            continue;
        }
        flush(
            &mut out,
            &mut pending,
            &mut answered,
            &results,
            assembled.spill_folder,
            vision,
        );
        match &e.kind {
            EntryKind::AssistantTurn => {
                if !e.text.trim().is_empty() {
                    push(&mut out, Role::Assistant, Block::Text(e.text.clone()));
                }
            }
            _ => {
                push(&mut out, Role::User, Block::Text(non_empty(&e.text)));
                // A user's attachments follow the text they came with.
                for b in image_blocks(e, vision) {
                    push(&mut out, Role::User, b);
                }
            }
        }
    }
    flush(
        &mut out,
        &mut pending,
        &mut answered,
        &results,
        assembled.spill_folder,
        vision,
    );
    if out.first().is_some_and(|m| m.role == Role::Assistant) {
        out.insert(
            0,
            Message::user_text("(earlier conversation was summarized)"),
        );
    }
    // The notes ride at the tail of the final user message (after its tool
    // results, which must come first), past the last cache breakpoint.
    for e in body.iter().filter(|e| notes(e)) {
        push(&mut out, Role::User, Block::Text(non_empty(&e.text)));
    }
    out
}

/// Answers every pending tool_use in one user message, in call order.
fn flush<'a>(
    out: &mut Vec<Message>,
    pending: &mut Vec<&'a str>,
    answered: &mut HashSet<&'a str>,
    results: &HashMap<&str, &Entry>,
    folder: Option<&str>,
    vision: bool,
) {
    if pending.is_empty() {
        return;
    }
    // A user message must start with its tool results, so they never merge
    // into a preceding user message; there is none, the last is the assistant.
    let mut images: Vec<Block> = Vec::new();
    for id in pending.drain(..) {
        let e = results.get(id).copied();
        push(out, Role::User, result_block(id, e, folder));
        // A result's images come after every result (a user message
        // starts with its tool results), in call order.
        if let Some(e) = e.filter(|e| matches!(e.kind, EntryKind::ToolResult { .. })) {
            images.extend(image_blocks(e, vision));
        }
        answered.insert(id);
    }
    for b in images {
        push(out, Role::User, b);
    }
}

/// Our estimate of a request in tokens: every system block, every message
/// block (text, tool call input and name, tool result) and the tool
/// schemas, each counted with `count`.
pub fn estimate(req: &Request, count: impl Fn(&str) -> u32) -> u32 {
    let mut total: u32 = 0;
    let mut add = |n: u32| total = total.saturating_add(n);
    for b in &req.system {
        add(count(&b.text));
    }
    for m in &req.messages {
        for b in &m.blocks {
            match b {
                Block::Text(s) => add(count(s)),
                Block::ToolUse { name, input, .. } => {
                    add(count(name));
                    add(count(&canonical(input)));
                }
                Block::ToolResult { content, .. } => add(count(content)),
                Block::Image(img) => add(image_tokens(img)),
            }
        }
    }
    if !req.tools.is_empty() {
        add(count(
            &serde_json::to_string(&req.tools).unwrap_or_default(),
        ));
    }
    total
}

/// An image's estimated tokens (about w*h/750 from its header; a
/// header that cannot be read counts as the largest image sent).
pub fn image_tokens(img: &govrun_provider::Image) -> u32 {
    use govrun_provider::images;
    let (w, h) = images::dimensions(&img.data, img.media)
        .unwrap_or((images::LONG_SIDE_MAX, images::LONG_SIDE_MAX));
    images::estimate_tokens("anthropic", w, h)
}

/// The images an entry carries, as blocks: an image that gave way to the
/// per-request cap, or any image for a model that takes none, as one
/// line of text instead.
fn image_blocks(e: &Entry, vision: bool) -> impl Iterator<Item = Block> + '_ {
    e.images.iter().filter_map(move |i| {
        if i.dropped && i.room {
            return Some(Block::Text(room_line(&i.name)));
        }
        if i.dropped {
            return Some(Block::Text(not_resent_line(&i.name)));
        }
        if !vision {
            return Some(Block::Text(format!(
                "[image {} not sent: this model takes no images]",
                i.name
            )));
        }
        govrun_provider::ImageMedia::from_mime(&i.mime).map(|media| {
            Block::Image(govrun_provider::Image {
                media,
                data: i.data.clone(),
            })
        })
    })
}

/// The line an image that gave way to the per-request cap renders as.
pub fn room_line(name: &str) -> String {
    format!(
        "[image dropped to make room: {}]",
        govrun_govern::floor::sanitize(name)
    )
}

/// The line an image that gave way to the per-request cap leaves.
pub fn not_resent_line(name: &str) -> String {
    format!("[image {name} not resent]")
}

/// A tool input as JSON with every object's keys sorted, so the same input
/// always renders (and compares) the same.
pub fn canonical(v: &Value) -> String {
    serde_json::to_string(&sorted(v)).unwrap_or_default()
}

fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut pairs: Vec<(&String, &Value)> = m.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(
                pairs
                    .into_iter()
                    .map(|(k, v)| (k.clone(), sorted(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}
