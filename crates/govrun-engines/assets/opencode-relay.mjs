// govrun relay plugin for OpenCode, rewritten by govrun on every launch.
// Forwards each tool call to `govrun hook-relay --engine opencode`; a deny
// verdict becomes a thrown error (a refused call). Problems fail open.
// Written against OpenCode's public plugin API: https://opencode.ai/docs/plugins/

import { spawn } from "node:child_process";

// Read once: the launcher sets these for this OpenCode process only.
const GOVRUN_BIN = process.env.GOVRUN_BIN || "";
const GOVRUN_TASK_ID = process.env.GOVRUN_TASK_ID || "";

const RESPONSE_LIMIT = 64 * 1024;
const RELAY_TIMEOUT_MS = 5000;
const PENDING_LIMIT = 1000;

if (!GOVRUN_BIN) {
  console.error("govrun: GOVRUN_BIN is not set; the govrun relay plugin is inactive");
}

// Tool arguments seen before each call, keyed by call id, so the
// after-call record can carry them. Bounded; the oldest entry goes first.
const pendingArgs = new Map();

function remember(callID, args) {
  if (!callID) return;
  pendingArgs.set(callID, args);
  while (pendingArgs.size > PENDING_LIMIT) {
    pendingArgs.delete(pendingArgs.keys().next().value);
  }
}

function take(callID) {
  if (!callID) return undefined;
  const args = pendingArgs.get(callID);
  pendingArgs.delete(callID);
  return args;
}

// Runs one relay call. Always resolves: to the parsed answer, or to null on
// any error or timeout.
function relay(payload) {
  if (!GOVRUN_BIN) return Promise.resolve(null);
  let body;
  try { body = JSON.stringify(payload); } catch { return Promise.resolve(null); }
  return new Promise((resolve) => {
    let out = "";
    let done = false;
    const finish = (value) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve(value);
    };
    let child;
    try {
      child = spawn(GOVRUN_BIN, ["hook-relay", "--engine", "opencode"], {
        env: { ...process.env, GOVRUN_TASK_ID },
        stdio: ["pipe", "pipe", "ignore"],
      });
    } catch {
      resolve(null);
      return;
    }
    const timer = setTimeout(() => {
      try { child.kill(); } catch {}
      finish(null);
    }, RELAY_TIMEOUT_MS);
    child.on("error", () => finish(null));
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => { out += chunk; });
    child.on("close", () => {
      try { finish(out.trim() ? JSON.parse(out) : null); } catch { finish(null); }
    });
    child.stdin.on("error", () => {});
    child.stdin.end(body);
  });
}

function truncate(value) {
  let text = "";
  if (typeof value === "string") {
    text = value;
  } else {
    try { text = JSON.stringify(value ?? null) ?? ""; } catch { text = ""; }
  }
  return text.length > RESPONSE_LIMIT ? text.slice(0, RESPONSE_LIMIT) : text;
}

export default async ({ directory }) => ({
  "tool.execute.before": async (input, output) => {
    const args = output?.args ?? {};
    remember(input?.callID, args);
    const answer = await relay({
      hook_event_name: "PreToolUse",
      session_id: input?.sessionID,
      tool_name: input?.tool,
      tool_input: args,
      cwd: directory,
    });
    const decision = answer?.hookSpecificOutput;
    if (decision?.permissionDecision === "deny") {
      take(input?.callID);
      throw new Error(decision.permissionDecisionReason || "govrun: denied by tool permission");
    }
    // "ask" and "allow" leave OpenCode's own permission flow in charge.
  },
  "tool.execute.after": async (input, output) => {
    const args = take(input?.callID) ?? input?.args ?? {};
    // Fire and forget: the record never delays or fails the tool call.
    relay({
      hook_event_name: "PostToolUse",
      session_id: input?.sessionID,
      tool_name: input?.tool,
      tool_input: args,
      tool_response: truncate(output?.output),
      cwd: directory,
    }).catch(() => {});
  },
});
