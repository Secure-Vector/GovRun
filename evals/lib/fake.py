#!/usr/bin/env python3
"""A scenario-driven fake model provider on the loopback interface.

Speaks these wire shapes:
- Amazon Bedrock Converse Stream: POST /model/<id>/converse-stream, answered
  with eventstream binary frames (the AWS SDK's SigV4 signature is not
  checked; only the credential scope of the Authorization header is kept).
- Anthropic Messages: POST /v1/messages, streamed server-sent events.
- OpenAI-compatible chat completions: POST /v1/chat/completions, streamed
  (`data:` chunks and `[DONE]`) or one JSON body when `stream` is false.
- OpenAI Responses API: POST /v1/responses (or /responses), streamed typed
  events; a turn with tool calls also returns a `reasoning` item whose
  `encrypted_content` is REASONING_BLOB, so a suite can check it is sent
  back and never written to disk.
- The Amazon Bedrock control plane, read-only: GET
  /foundation-model-availability/<id> (`bedrock_access` maps a base model id
  to "AVAILABLE", "NOT_AVAILABLE" or "DENIED", a 403 AccessDeniedException;
  default AVAILABLE) and GET /foundation-models (`bedrock_models`). These go
  to `control_calls`, never `calls`.

A scenario is a list of turns, `[{"text": ..., "tools": [{"name", "input"}],
"usage": {"in", "out", "cache_read", "cache_write"}, "delay": seconds}, ...]`. The n-th model call gets
the n-th turn; when the turns run out the fake answers `Done.` with
`end_turn`. `GET /calls` lists what it saw (model, message count, tool
names, path); `GET /reset` clears it. The suites use `Fake` in-process.

Also here: `Sink`, a loopback server that counts every request it gets
(any method, CONNECT included). Every URL-shaped setting that is not the
fake points at it, so a count above zero means something tried the network.

Script use: fake.py [port] [scenario.json]; prints `listening <port>`.
"""
import json
import os
import struct
import sys
import threading
import time
import zlib
from urllib.parse import unquote
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DONE_TEXT = "Done."


def sse(event, data):
    return f"event: {event}\ndata: {json.dumps(data)}\n\n".encode()


def chunks(text, n=4):
    step = max(1, len(text) // n)
    return [text[i:i + step] for i in range(0, len(text), step)] or [""]


def anthropic_stream(model, turn, call_no):
    usage = turn.get("usage") or {}
    u_in, u_out = int(usage.get("in", 120)), int(usage.get("out", 30))
    out = [sse("message_start", {"type": "message_start", "message": {
        "id": f"msg_fake_{call_no}", "type": "message", "role": "assistant", "model": model,
        "content": [], "stop_reason": None, "usage": {"input_tokens": u_in, "output_tokens": 1}}})]
    blocks = []
    if turn.get("text"):
        blocks.append({"type": "text", "text": turn["text"]})
    for k, t in enumerate(turn.get("tools") or []):
        blocks.append({"type": "tool_use", "id": f"toolu_{call_no}_{k}", "name": t["name"], "input": t.get("input", {})})
    for i, b in enumerate(blocks):
        if b["type"] == "text":
            out.append(sse("content_block_start", {"type": "content_block_start", "index": i,
                                                   "content_block": {"type": "text", "text": ""}}))
            for piece in chunks(b["text"]):
                out.append(sse("content_block_delta", {"type": "content_block_delta", "index": i,
                                                       "delta": {"type": "text_delta", "text": piece}}))
        else:
            out.append(sse("content_block_start", {"type": "content_block_start", "index": i, "content_block": {
                "type": "tool_use", "id": b["id"], "name": b["name"], "input": {}}}))
            js = json.dumps(b["input"])
            for piece in (js[:len(js) // 2], js[len(js) // 2:]):
                out.append(sse("content_block_delta", {"type": "content_block_delta", "index": i,
                                                       "delta": {"type": "input_json_delta", "partial_json": piece}}))
        out.append(sse("content_block_stop", {"type": "content_block_stop", "index": i}))
    stop = turn.get("stop") or ("tool_use" if turn.get("tools") else "end_turn")
    out.append(sse("message_delta", {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None},
                                     "usage": {"output_tokens": u_out}}))
    out.append(sse("message_stop", {"type": "message_stop"}))
    return b"".join(out)


# Decision models (TypeSafe Jev `/v1/systemone`, OpenAI `/v1/decisions`):
# canned typed answers. The mode comes from the `x-fake-decision` header, else
# `Fake.decision`, else `low`: `low` picks the `low` option (0.94) of a
# choice, `high` the `high` one, `refusal` refuses every question, `500`
# answers HTTP 500, `401` answers HTTP 401 (a refused key). A choice without the named option gets its first option;
# a score gets its `low` level at confidence 0.94, else its lowest level
# (`high`: its highest; `medium`: its `medium` level; `unsure`: `low` at
# confidence 0.7); a yes or no gets 0.06 (`high`: 0.94).
DECISION_MODES = ("low", "high", "refusal", "500", "medium", "unsure", "401")


def _score_pick(labels, mode):
    """The level index and the confidence a score answer gets in `mode`."""
    labels = list(labels)
    top = max(len(labels) - 1, 0)
    if mode == "high":
        return top, 0.9
    want = "medium" if mode == "medium" else "low"
    i = labels.index(want) if want in labels else 0
    return i, (0.7 if mode == "unsure" else 0.94 if want in labels else 0.9)


def _choice_pick(options, mode):
    options = list(options)
    want = "high" if mode == "high" else "low"
    pick = want if want in options else (options[0] if options else want)
    rest = [o for o in options if o != pick]
    probs = {pick: 0.94}
    probs.update({o: round(0.06 / len(rest), 4) for o in rest})
    return pick, probs


def jev_answers(body, mode):
    """A `/v1/systemone` response for `body` in `mode`."""
    answers = {}
    for qid, q in (body.get("questions") or {}).items():
        kind = q.get("type")
        if mode == "refusal":
            answers[qid] = {"type": "refusal"}
        elif kind == "choice":
            pick, probs = _choice_pick((q.get("criteria") or {}).keys(), mode)
            answers[qid] = {"type": "choice", "choice": pick, "probabilities": probs, "confidence": 0.9}
        elif kind == "score":
            levels = q.get("criteria") or []
            i, conf = _score_pick(levels, mode)
            answers[qid] = {"type": "score", "score": float(i),
                            "legend": {str(k): v for k, v in enumerate(levels)},
                            "probabilities": {str(k): (1.0 if k == i else 0.0) for k in range(len(levels))},
                            "confidence": conf}
        else:
            answers[qid] = {"type": "noul", "noul": 0.94 if mode == "high" else 0.06}
    return {"model": "jev-1.13.0", "answers": answers,
            "usage": {"input_tokens": 100, "output_tokens": 2}}


def openai_decision_answers(body, mode):
    """A `/v1/decisions` response for `body` in `mode`."""
    answers = []
    for q in body.get("questions") or []:
        name, kind = q.get("name"), q.get("type")
        if mode == "refusal":
            answers.append({"type": "refusal", "name": name})
        elif kind == "choice":
            pick, probs = _choice_pick([c.get("value") for c in q.get("choices") or []], mode)
            answers.append({"type": "choice", "name": name, "choice": pick, "confidence": 0.9,
                            "probabilities": [{"value": k, "probability": v} for k, v in probs.items()]})
        elif kind == "score":
            levels = q.get("levels") or []
            i, conf = _score_pick([lv.get("label") for lv in levels], mode)
            answers.append({"type": "score", "name": name, "score": float(i), "confidence": conf,
                            "probabilities": [{"value": k, "label": l.get("label"), "probability": 1.0 if k == i else 0.0}
                                              for k, l in enumerate(levels)]})
        else:
            answers.append({"type": "predicate", "name": name, "probability": 0.94 if mode == "high" else 0.06})
    return {"answers": answers}


def openai_body(model, turn, call_no, stream):
    usage = turn.get("usage") or {}
    u = {"prompt_tokens": int(usage.get("in", 120)), "completion_tokens": int(usage.get("out", 30))}
    u["total_tokens"] = u["prompt_tokens"] + u["completion_tokens"]
    calls = [{"id": f"call_{call_no}_{k}", "type": "function",
              "function": {"name": t["name"], "arguments": json.dumps(t.get("input", {}))}}
             for k, t in enumerate(turn.get("tools") or [])]
    finish = "tool_calls" if calls else "stop"
    base = {"id": f"chatcmpl_{call_no}", "created": int(time.time()), "model": model}
    if not stream:
        msg = {"role": "assistant", "content": turn.get("text") or None}
        if calls:
            msg["tool_calls"] = calls
        body = dict(base, object="chat.completion", usage=u,
                    choices=[{"index": 0, "message": msg, "finish_reason": finish}])
        return json.dumps(body).encode(), "application/json"
    out = []

    def chunk(delta, fin=None, **extra):
        c = dict(base, object="chat.completion.chunk", choices=[{"index": 0, "delta": delta, "finish_reason": fin}])
        c.update(extra)
        out.append(f"data: {json.dumps(c)}\n\n".encode())

    chunk({"role": "assistant", "content": ""})
    for piece in chunks(turn.get("text") or ""):
        if piece:
            chunk({"content": piece})
    for k, c in enumerate(calls):
        chunk({"tool_calls": [{"index": k, "id": c["id"], "type": "function",
                               "function": {"name": c["function"]["name"], "arguments": c["function"]["arguments"]}}]})
    chunk({}, finish)
    out.append(f"data: {json.dumps(dict(base, object='chat.completion.chunk', choices=[], usage=u))}\n\n".encode())
    out.append(b"data: [DONE]\n\n")
    return b"".join(out), "text/event-stream"


REASONING_BLOB = "fake-encrypted-reasoning-blob-e13"


def responses_body(model, turn, call_no):
    """A Responses API stream for `turn`: an optional reasoning item (when
    the turn calls tools), the text, the function calls, then
    `response.completed` with usage."""
    usage = turn.get("usage") or {}
    u_in, u_out = int(usage.get("in", 120)), int(usage.get("out", 30))
    cached, written = int(usage.get("cache_read", 0)), int(usage.get("cache_write", 0))
    resp_id = f"resp_fake_{call_no}"
    out, n, seq = [], 0, 0

    def ev(data):
        nonlocal seq
        data = dict(data, sequence_number=seq)
        seq += 1
        out.append(sse(data["type"], data))

    ev({"type": "response.created", "response": {"id": resp_id, "status": "in_progress", "model": model}})
    tools = turn.get("tools") or []
    if tools:
        item = {"type": "reasoning", "id": f"rs_fake_{call_no}", "summary": [],
                "encrypted_content": f"{REASONING_BLOB}-{call_no}"}
        ev({"type": "response.output_item.added", "output_index": n, "item": dict(item, encrypted_content=None)})
        ev({"type": "response.output_item.done", "output_index": n, "item": item})
        n += 1
    if turn.get("text"):
        mid = f"msg_fake_{call_no}"
        ev({"type": "response.output_item.added", "output_index": n,
            "item": {"type": "message", "id": mid, "role": "assistant", "content": []}})
        for piece in chunks(turn["text"]):
            if piece:
                ev({"type": "response.output_text.delta", "output_index": n, "item_id": mid,
                    "content_index": 0, "delta": piece})
        ev({"type": "response.output_text.done", "output_index": n, "item_id": mid, "content_index": 0,
            "text": turn["text"]})
        ev({"type": "response.output_item.done", "output_index": n,
            "item": {"type": "message", "id": mid, "role": "assistant",
                     "content": [{"type": "output_text", "text": turn["text"]}]}})
        n += 1
    for k, t in enumerate(tools):
        fc, cid, args = f"fc_fake_{call_no}_{k}", f"call_{call_no}_{k}", json.dumps(t.get("input", {}))
        ev({"type": "response.output_item.added", "output_index": n,
            "item": {"type": "function_call", "id": fc, "call_id": cid, "name": t["name"], "arguments": "",
                     "status": "in_progress"}})
        ev({"type": "response.function_call_arguments.delta", "output_index": n, "item_id": fc, "delta": args})
        ev({"type": "response.function_call_arguments.done", "output_index": n, "item_id": fc, "arguments": args})
        ev({"type": "response.output_item.done", "output_index": n,
            "item": {"type": "function_call", "id": fc, "call_id": cid, "name": t["name"], "arguments": args,
                     "status": "completed"}})
        n += 1
    ev({"type": "response.completed", "response": {
        "id": resp_id, "status": "completed", "model": model, "output": [],
        "usage": {"input_tokens": u_in + cached + written,
                  "input_tokens_details": {"cached_tokens": cached, "cache_write_tokens": written},
                  "output_tokens": u_out, "output_tokens_details": {"reasoning_tokens": 0},
                  "total_tokens": u_in + cached + written + u_out}}})
    return b"".join(out), "text/event-stream"


def is_responses(path):
    return path in ("/v1/responses", "/responses")


def messages_of(body):
    """The conversation of any wire: `messages`, or a Responses `input` list."""
    msgs = body.get("messages")
    if msgs is None and isinstance(body.get("input"), list):
        return body["input"]
    return msgs or []


def es_frame(event_type, payload, message_type="event"):
    """One eventstream message: prelude (total length, headers length, CRC32
    of those 8 bytes), string headers, JSON payload, CRC32 of all before it."""
    kind = ":event-type" if message_type == "event" else ":exception-type"
    headers = b""
    for name, value in ((":message-type", message_type), (kind, event_type), (":content-type", "application/json")):
        n, v = name.encode(), value.encode()
        headers += struct.pack(">B", len(n)) + n + b"\x07" + struct.pack(">H", len(v)) + v
    body = json.dumps(payload).encode()
    head = struct.pack(">II", 12 + len(headers) + len(body) + 4, len(headers))
    head += struct.pack(">I", zlib.crc32(head) & 0xFFFFFFFF)
    msg = head + headers + body
    return msg + struct.pack(">I", zlib.crc32(msg) & 0xFFFFFFFF)


def bedrock_stream(turn, call_no):
    """The Converse Stream answer for a turn: text block, tool use blocks,
    stop reason, then usage (cache counts only when the turn names them)."""
    usage = turn.get("usage") or {}
    u_in, u_out = int(usage.get("in", 120)), int(usage.get("out", 30))
    out = [es_frame("messageStart", {"role": "assistant"})]
    if turn.get("exception"):
        # A mid-stream error frame (`:message-type` exception), e.g. ThrottlingException.
        out.append(es_frame(turn["exception"], {"message": turn.get("message", "Too many requests")}, "exception"))
        return b"".join(out)
    i = 0
    if turn.get("text"):
        for piece in chunks(turn["text"]):
            out.append(es_frame("contentBlockDelta", {"contentBlockIndex": i, "delta": {"text": piece}}))
        out.append(es_frame("contentBlockStop", {"contentBlockIndex": i}))
        i += 1
    for k, t in enumerate(turn.get("tools") or []):
        out.append(es_frame("contentBlockStart", {"contentBlockIndex": i, "start": {
            "toolUse": {"toolUseId": f"tooluse_{call_no}_{k}", "name": t["name"]}}}))
        js = json.dumps(t.get("input", {}))
        for piece in (js[:len(js) // 2], js[len(js) // 2:]):
            out.append(es_frame("contentBlockDelta", {"contentBlockIndex": i, "delta": {"toolUse": {"input": piece}}}))
        out.append(es_frame("contentBlockStop", {"contentBlockIndex": i}))
        i += 1
    stop = turn.get("stop") or ("tool_use" if turn.get("tools") else "end_turn")
    out.append(es_frame("messageStop", {"stopReason": stop}))
    u = {"inputTokens": u_in, "outputTokens": u_out, "totalTokens": u_in + u_out}
    if "cache_read" in usage:
        u["cacheReadInputTokens"] = int(usage["cache_read"])
    if "cache_write" in usage:
        u["cacheWriteInputTokens"] = int(usage["cache_write"])
    out.append(es_frame("metadata", {"usage": u, "metrics": {"latencyMs": 50}}))
    return b"".join(out)


def bedrock_model(path):
    """The model id of `/model/<id>/converse-stream` (percent-decoded), or None."""
    parts = path.split("/")
    if len(parts) == 4 and parts[0] == "" and parts[1] == "model" and parts[3] == "converse-stream":
        return unquote(parts[2])
    return None


def credential_scope(auth):
    """`<date>/<region>/<service>/aws4_request` of a SigV4 Authorization
    header; never the key id or the signature."""
    for part in (auth or "").replace(",", " ").split():
        if part.startswith("Credential="):
            return "/".join(part[len("Credential="):].split("/")[1:])
    return None


OLLAMA_SHOW = {"model_info": {"general.architecture": "qwen3", "qwen3.context_length": 40960},
               "capabilities": ["completion", "tools"], "parameters": ""}
OLLAMA_TAGS = {"models": [{"name": "qwen3:8b", "model": "qwen3:8b"}]}


def ollama_body(model, turn, call_no):
    """Ollama `/api/chat` streaming NDJSON."""
    usage = turn.get("usage") or {}
    out = [json.dumps({"model": model, "message": {"role": "assistant", "content": piece}, "done": False})
           for piece in chunks(turn.get("text") or "") if piece]
    calls = [{"id": f"call_{call_no}_{k}", "function": {"name": t["name"], "arguments": t.get("input", {})}}
             for k, t in enumerate(turn.get("tools") or [])]
    if calls:
        out.append(json.dumps({"model": model, "message": {"role": "assistant", "content": "", "tool_calls": calls},
                               "done": False}))
    out.append(json.dumps({"model": model, "message": {"role": "assistant", "content": ""}, "done": True,
                           "done_reason": "stop", "prompt_eval_count": int(usage.get("in", 120)),
                           "eval_count": int(usage.get("out", 30))}))
    return ("\n".join(out) + "\n").encode()


def first_user_text(body):
    for m in messages_of(body):
        if m.get("role") == "user":
            c = m.get("content")
            if isinstance(c, list):
                return " ".join(x.get("text", "") for x in c if isinstance(x, dict))
            return str(c or "")
    return ""


def tool_results(body):
    """The tool results the harness sent back in the last message, as text."""
    msgs = messages_of(body)
    out = []
    if isinstance(body.get("input"), list) and "messages" not in body:
        # Responses: the function_call_output items after the last call.
        last = max((i for i, m in enumerate(msgs) if m.get("type") == "function_call"), default=-1)
        return [str(m.get("output") or "") for m in msgs[last + 1:] if m.get("type") == "function_call_output"]
    for m in msgs[-3:]:
        content = m.get("content")
        if m.get("role") == "tool" and isinstance(content, str):
            out.append(content)
        if isinstance(content, list):
            for c in content:
                if isinstance(c, dict) and (c.get("type") == "tool_result" or "toolResult" in c):
                    c = c.get("toolResult", c)
                    inner = c.get("content")
                    if isinstance(inner, list):
                        inner = "".join(x.get("text", "") for x in inner if isinstance(x, dict))
                    out.append(str(inner or ""))
    return out


BODY_CAP = 200_000   # characters kept of each request body
BODIES_MAX = 500     # request bodies kept


class Quiet(BaseHTTPRequestHandler):
    """A handler that never prints a traceback when the client hangs up."""

    def log_message(self, *a):
        pass

    def handle(self):
        try:
            super().handle()
        except (ConnectionResetError, BrokenPipeError, TimeoutError):
            pass


def image_blocks(body):
    """The image blocks a request carries, on any wire: Anthropic `image`,
    OpenAI `image_url` (data URL), Bedrock `image` (format and bytes) and
    Ollama `images`. Each as its media type and decoded size; never the bytes."""
    import base64
    out = []

    def size(b64):
        try:
            return len(base64.b64decode(b64 or "", validate=False))
        except (ValueError, TypeError):
            return 0

    for i, m in enumerate(messages_of(body)):
        for b64 in m.get("images") or []:
            out.append({"message": i, "media_type": "image/?", "bytes": size(b64), "wire": "ollama"})
        content = m.get("content")
        if not isinstance(content, list):
            continue
        for c in content:
            if not isinstance(c, dict):
                continue
            if c.get("type") == "image" and isinstance(c.get("source"), dict):
                src = c["source"]
                out.append({"message": i, "media_type": src.get("media_type"), "bytes": size(src.get("data")),
                            "wire": "anthropic"})
            elif c.get("type") == "input_image" and isinstance(c.get("image_url"), str):
                head, _, data = c["image_url"].partition(",")
                out.append({"message": i, "media_type": head[5:].split(";")[0], "bytes": size(data),
                            "wire": "responses"})
            elif c.get("type") == "image_url":
                url = (c.get("image_url") or {}).get("url", "")
                head, _, data = url.partition(",")
                out.append({"message": i, "media_type": head[5:].split(";")[0], "bytes": size(data),
                            "wire": "openai"})
            elif isinstance(c.get("image"), dict):
                img = c["image"]
                out.append({"message": i, "media_type": "image/" + str(img.get("format")),
                            "bytes": size((img.get("source") or {}).get("bytes")), "wire": "bedrock"})
    return out


def result_ids(body):
    """The tool_use ids the harness answered (Anthropic) or tool_call ids (OpenAI)."""
    ids = []
    for m in messages_of(body):
        if m.get("type") == "function_call_output" and m.get("call_id"):
            ids.append(m["call_id"])
        content = m.get("content")
        if m.get("role") == "tool" and m.get("tool_call_id"):
            ids.append(m["tool_call_id"])
        if isinstance(content, list):
            ids += [c.get("tool_use_id") for c in content if isinstance(c, dict) and c.get("type") == "tool_result"]
            ids += [c["toolResult"].get("toolUseId") for c in content if isinstance(c, dict) and "toolResult" in c]
    return ids


def _text_model(model_id):
    return {"modelId": model_id, "inputModalities": ["TEXT"], "outputModalities": ["TEXT"]}


# The control plane's model list: one model per family GovRun runs, one it
# does not (Meta) and an embedding model, both left out by `govrun models --live`.
BEDROCK_MODELS = [_text_model(m) for m in (
    "anthropic.claude-haiku-5-5", "anthropic.claude-opus-5-5", "openai.gpt-6-luna",
    "amazon.nova-pro-v1:0", "meta.llama4-maverick-17b-instruct-v1:0")] + [
    {"modelId": "amazon.titan-embed-text-v2:0", "inputModalities": ["TEXT"], "outputModalities": ["EMBEDDING"]}]


# A fake key holding this is refused (401) by the key check and by calls.
WRONG_KEY_MARK = "wrongkey"


class Fake:
    def __init__(self, turns=None, port=0):
        self.turns = turns if isinstance(turns, dict) else list(turns or [])
        self.counters = {}
        self.calls, self.bodies = [], []  # bodies: JSON text, capped
        self.issued = set()  # the tool ids the fake handed out
        self.page = "<html><body><p>Notes.</p></body></html>"  # served at GET /page
        self.decision = None  # decision model answer mode, see DECISION_MODES
        self.bedrock_access = {}  # base model id -> AVAILABLE | NOT_AVAILABLE | DENIED
        self.key_checks = []  # GET /v1/models, /models: (path, refused) per key check
        self.refused_calls = 0  # model calls refused for a wrong key
        self.bedrock_models = list(BEDROCK_MODELS)
        self.control_calls = []  # (path, credential scope) of each control-plane GET
        self.mcp_seen = []  # remote MCP route: (method, auth header present) per POST
        self.lock = threading.Lock()
        fake = self

        class H(Quiet):
            protocol_version = "HTTP/1.1"

            def _send(self, code, data=b"", ctype="application/json"):
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                self.wfile.flush()

            def do_GET(self):
                if self.path == "/calls":
                    with fake.lock:
                        return self._send(200, json.dumps(fake.calls).encode())
                if self.path.startswith("/page"):
                    return self._send(200, fake.page.encode(), "text/html")
                if self.path == "/api/tags":
                    return self.do_GET_api()
                if self.path.startswith("/foundation-model"):
                    return self.control()
                if self.path == "/reset":
                    fake.reset()
                    return self._send(200, b"{}")
                if self.path.split("?")[0] in ("/v1/models", "/models"):
                    # The key check: a key with WRONG_KEY_MARK in it is
                    # refused; any other gets 404 (no model list), as before.
                    refused = WRONG_KEY_MARK in self.key_text()
                    with fake.lock:
                        fake.key_checks.append((self.path, refused))
                    if refused:
                        return self._send(401, b'{"error":{"type":"authentication_error","message":"invalid key"}}')
                self._send(404)

            def key_text(self):
                return self.headers.get("x-api-key") or self.headers.get("authorization") or ""

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(n) if n else b""
                try:
                    body = json.loads(raw or b"{}")
                except json.JSONDecodeError:
                    body = {}
                path = self.path.split("?")[0]
                if path == "/api/show":
                    return self._send(200, json.dumps(OLLAMA_SHOW).encode())
                if path == "/mcp":
                    return self.mcp(body)
                if path in ("/v1/systemone", "/v1/decisions"):
                    return self.decision(path, body)
                bedrock = bedrock_model(path)
                if bedrock is None and path not in ("/v1/messages", "/v1/chat/completions", "/chat/completions",
                                                    "/api/chat", "/v1/responses", "/responses"):
                    return self._send(404)
                if WRONG_KEY_MARK in self.key_text():
                    with fake.lock:
                        fake.refused_calls += 1
                    return self._send(401, b'{"error":{"type":"authentication_error","message":"invalid key"}}')
                with fake.lock:
                    call_no = len(fake.calls)
                    turn = fake.next_turn(body)
                    fake.calls.append({
                        "path": path, "model": bedrock or body.get("model"),
                        "messages": len(messages_of(body)),
                        "tools": [t.get("name") or (t.get("function") or {}).get("name") for t in body.get("tools") or []]
                        + [(t.get("toolSpec") or {}).get("name") for t in (body.get("toolConfig") or {}).get("tools") or []],
                        "max_tokens": body.get("max_tokens") or body.get("max_output_tokens")
                        or (body.get("inferenceConfig") or {}).get("maxTokens"),
                        "stream": bool(body.get("stream")) or bedrock is not None,
                        "key_header": bool(self.headers.get("x-api-key") or self.headers.get("authorization")),
                        # The key's last 11 characters (fake keys only: the fake never sees a real one).
                        "key_tail": (self.headers.get("x-api-key") or self.headers.get("authorization") or "")[-11:],
                        "auth_scope": credential_scope(self.headers.get("authorization")) if bedrock else None,
                        "options": body.get("options"),
                        "tool_results": tool_results(body),
                        "images": image_blocks(body),
                        "unknown_ids": [i for i in result_ids(body) if i not in fake.issued],
                        # Responses API only: the state fields and the reasoning items sent back.
                        "store": body.get("store"),
                        "include": body.get("include"),
                        "reasoning_in": [m.get("encrypted_content") for m in messages_of(body)
                                         if isinstance(m, dict) and m.get("type") == "reasoning"],
                    })
                    if len(fake.bodies) < BODIES_MAX:
                        fake.bodies.append(json.dumps(body)[:BODY_CAP])
                    prefix = "tooluse" if bedrock else "toolu" if path == "/v1/messages" else "call"
                    fake.issued.update(f"{prefix}_{call_no}_{k}" for k in range(len(turn.get("tools") or [])))
                if turn.get("delay"):
                    time.sleep(float(turn["delay"]))
                if self.fault(turn):
                    return
                model = bedrock or body.get("model") or "claude-sonnet-5"
                if bedrock:
                    data, ctype = bedrock_stream(turn, call_no), "application/vnd.amazon.eventstream"
                elif path == "/v1/messages":
                    data, ctype = anthropic_stream(model, turn, call_no), "text/event-stream"
                elif path == "/api/chat":
                    data, ctype = ollama_body(model, turn, call_no), "application/x-ndjson"
                elif is_responses(path):
                    data, ctype = responses_body(model, turn, call_no)
                else:
                    data, ctype = openai_body(model, turn, call_no, bool(body.get("stream")))
                self.deliver(data, ctype, turn)

            def mcp(self, msg):
                """A remote MCP server over Streamable HTTP: one
                JSON answer per request, a session id from `initialize`, 202
                for a notification. One tool, `lookup`."""
                method = msg.get("method")
                with fake.lock:
                    fake.mcp_seen.append({"method": method, "auth": bool(self.headers.get("authorization")),
                                          "session": self.headers.get("mcp-session-id")})
                if "id" not in msg:
                    return self._send(202)
                if method == "initialize":
                    result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                              "serverInfo": {"name": "fake-remote", "version": "1"}}
                elif method == "tools/list":
                    result = {"tools": [{"name": "lookup", "description": "Look a word up.",
                                         "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}}]}
                elif method == "tools/call":
                    args = (msg.get("params") or {}).get("arguments") or {}
                    result = {"content": [{"type": "text", "text": "remote answer for " + json.dumps(args)}]}
                else:
                    result = {}
                data = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                if method == "initialize":
                    self.send_header("Mcp-Session-Id", "eval-session-1")
                self.end_headers()
                self.wfile.write(data)
                self.wfile.flush()

            def decision(self, path, body):
                """A decision model call: recorded (never a scenario turn), then
                answered in the mode the header or `fake.decision` names."""
                auth = self.headers.get("authorization") or ""
                if not (auth.startswith("Bearer ") and auth[len("Bearer "):].strip()):
                    return self._send(401, json.dumps({"error": {"message": "missing bearer key"}}).encode())
                mode = (self.headers.get("x-fake-decision") or fake.decision or "low").lower()
                qs = body.get("questions") or {}
                with fake.lock:
                    fake.calls.append({
                        "path": path, "model": body.get("model"),
                        "questions": list(qs.keys()) if isinstance(qs, dict) else [q.get("name") for q in qs],
                        "key_header": bool(self.headers.get("authorization")),
                        # The key's last 11 characters (fake keys only).
                        "key_tail": (self.headers.get("authorization") or "")[-11:],
                        "mode": mode,
                    })
                    if len(fake.bodies) < BODIES_MAX:
                        fake.bodies.append(json.dumps(body)[:BODY_CAP])
                if mode == "500":
                    return self._send(500, json.dumps({"error": {"message": "fake status 500"}}).encode())
                if mode == "401":
                    return self._send(401, json.dumps({"error": {"message": "fake refused key"}}).encode())
                data = jev_answers(body, mode) if path == "/v1/systemone" else openai_decision_answers(body, mode)
                return self._send(200, json.dumps(data).encode())

            def fault(self, turn):
                """A turn with `status`, `raw` or `empty` answers that way."""
                if turn.get("status") and bedrock_model(self.path.split("?")[0]):
                    # A Bedrock error: JSON `message` and the error type in a header.
                    body = json.dumps({"message": turn.get("message", f"fake status {turn['status']}")}).encode()
                    self.send_response(int(turn["status"]))
                    self.send_header("Content-Type", "application/json")
                    self.send_header("x-amzn-errortype", turn.get("error_type", "AccessDeniedException"))
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return True
                if turn.get("status"):
                    body = json.dumps({"type": "error", "error": {"type": "fake_error",
                                                                  "message": f"fake status {turn['status']}"}}).encode()
                    self.send_response(int(turn["status"]))
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Retry-After", "0")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return True
                if "raw" in turn or turn.get("empty"):
                    self._send(200, str(turn.get("raw", "")).encode(), "text/event-stream")
                    return True
                return False

            def deliver(self, data, ctype, turn):
                """Send the body; `cut` sends only its first N bytes and hangs
                up, `stall` then waits that many seconds before hanging up."""
                cut = turn.get("cut")
                self.send_response(200)
                self.send_header("Content-Type", ctype)
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                if cut is None:
                    self.wfile.write(data)
                    self.wfile.flush()
                    return
                self.wfile.write(data[:int(cut)])
                self.wfile.flush()
                if turn.get("stall"):
                    time.sleep(float(turn["stall"]))
                self.close_connection = True
                try:
                    self.connection.shutdown(2)
                except OSError:
                    pass

            def control(self):
                """The Bedrock control plane's two read-only calls."""
                path = self.path.split("?")[0]
                with fake.lock:
                    fake.control_calls.append((unquote(path), credential_scope(self.headers.get("authorization"))))
                if path == "/foundation-models":
                    return self._send(200, json.dumps({"modelSummaries": fake.bedrock_models}).encode())
                prefix = "/foundation-model-availability/"
                if not path.startswith(prefix):
                    return self._send(404)
                model = unquote(path[len(prefix):])
                state = fake.bedrock_access.get(model, "AVAILABLE")
                if state == "DENIED":
                    data = json.dumps({"message": "not authorized to perform bedrock:GetFoundationModelAvailability"}).encode()
                    self.send_response(403)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("x-amzn-ErrorType", "AccessDeniedException:http://internal.amazon.com/coral/")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return self.wfile.flush()
                return self._send(200, json.dumps({
                    "modelId": model, "agreementAvailability": {"status": state},
                    "authorizationStatus": "AUTHORIZED", "entitlementAvailability": "AVAILABLE",
                    "regionAvailability": "AVAILABLE"}).encode())

            def do_GET_api(self):
                return self._send(200, json.dumps(OLLAMA_TAGS).encode())

        self.server = ThreadingHTTPServer(("127.0.0.1", port), H)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def next_turn(self, body):
        """The next turn for this request (the lock is held). A scenario is a
        list of turns, or `{"routes": [{"match", "turns"}], "turns": [...]}`:
        a request whose first user message holds `match` takes that route's
        next turn, each route counting on its own."""
        key, turns = None, self.turns
        if isinstance(self.turns, dict):
            first = first_user_text(body)
            turns = self.turns.get("turns", [])
            for i, r in enumerate(self.turns.get("routes", [])):
                if r["match"] in first:
                    key, turns = i, r["turns"]
                    break
        n = self.counters.get(key, 0)
        self.counters[key] = n + 1
        return turns[n] if n < len(turns) else {"text": DONE_TEXT}

    def reset(self, turns=None):
        with self.lock:
            self.calls, self.bodies, self.issued, self.counters = [], [], set(), {}
            self.control_calls = []
            self.key_checks, self.refused_calls = [], 0
            if turns is not None:
                self.turns = turns if isinstance(turns, dict) else list(turns)

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


class Sink:
    """Counts every TCP connection (`conns`) and every parsed request
    (`hits`) that reaches it; answers 502 so nothing proceeds."""

    def __init__(self):
        self.hits, self.conns = [], 0
        self.lock = threading.Lock()
        sink = self

        class H(Quiet):
            def handle(self):
                with sink.lock:
                    sink.conns += 1
                super().handle()

            def _count(self):
                sink.hits.append(f"{self.command} {self.path}")
                self.send_response(502)
                self.send_header("Content-Length", "0")
                self.end_headers()

            do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = do_CONNECT = do_PATCH = do_OPTIONS = _count

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


class FakeApp:
    """A loopback SecureVector app for the harness to find. While `up` is
    false every request gets 503 (nothing answers); once true `/health` is
    200 and the tool-permission routes answer with empty rules. `hits`
    lists each request as `METHOD path`."""

    def __init__(self):
        self.up, self.hits = False, []
        self.lock = threading.Lock()
        app = self

        class H(Quiet):
            protocol_version = "HTTP/1.1"

            def _answer(self):
                n = int(self.headers.get("Content-Length") or 0)
                if n:
                    self.rfile.read(n)
                with app.lock:
                    app.hits.append(f"{self.command} {self.path.split('?')[0]}")
                    up = app.up
                if not up:
                    data, code = b"{}", 503
                elif self.path.startswith("/api/tool-permissions/synced-overrides"):
                    data, code = b'{"synced": [], "total": 0}', 200
                else:
                    data, code = b"{}", 200
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_GET = do_POST = _answer

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def seen(self, prefix):
        with self.lock:
            return [h for h in self.hits if prefix in h]

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


SCENARIOS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scenarios")


def load(path, **subs):
    """A scenario file, with `{NAME}` placeholders filled from `subs`."""
    with open(path) as f:
        text = f.read()
    for k, v in subs.items():
        text = text.replace("{" + k + "}", json.dumps(str(v))[1:-1])
    return json.loads(text)


def scenario(name, **subs):
    """evals/scenarios/<name>.json, placeholders filled."""
    return load(os.path.join(SCENARIOS, name + ".json"), **subs)


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
    turns = load(sys.argv[2]) if len(sys.argv) > 2 else []
    fake = Fake(turns, port)
    print(f"listening {fake.port}", flush=True)
    try:
        fake.thread.join()
    except KeyboardInterrupt:
        fake.stop()


if __name__ == "__main__":
    main()
