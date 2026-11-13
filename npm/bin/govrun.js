#!/usr/bin/env node
"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawn } = require("child_process");

const TARGET_MAP = {
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "linux-x64": "x86_64-unknown-linux-gnu",
  "linux-arm64": "aarch64-unknown-linux-gnu",
  "win32-x64": "x86_64-pc-windows-msvc",
  "win32-arm64": "aarch64-pc-windows-msvc",
};

const FORWARDED_SIGNALS = ["SIGINT", "SIGTERM", "SIGHUP"];

/** Signals the wrapper forwards to the child with `kill`. None on Windows:
 * there Ctrl-C and Ctrl-Break reach the child through the shared console,
 * and `kill` would only terminate it outright. */
function forwardedSignals(platform = process.platform) {
  return platform === "win32" ? [] : FORWARDED_SIGNALS;
}

function resolveBinaryPath(platform = process.platform, arch = process.arch) {
  if (process.env.GOVRUN_BINARY_PATH) {
    return process.env.GOVRUN_BINARY_PATH;
  }
  const key = `${platform}-${arch}`;
  const target = TARGET_MAP[key];
  if (!target) {
    return null;
  }
  const name = platform === "win32" ? `govrun-${target}.exe` : `govrun-${target}`;
  return path.join(__dirname, name);
}

function main() {
  const binaryPath = resolveBinaryPath();
  if (!binaryPath || !fs.existsSync(binaryPath)) {
    console.error(
      "govrun: the native binary was not found. If install failed, try reinstalling " +
        "(npm i -g @securevector/govrun) or set GOVRUN_BINARY_PATH to a local build " +
        "(cargo build --release -p govrun)."
    );
    process.exit(1);
  }

  const child = spawn(binaryPath, process.argv.slice(2), {
    stdio: "inherit",
  });

  // Forward termination signals to the child, so Ctrl-C (and friends)
  // reach the process actually doing the work instead of just killing
  // this thin wrapper and orphaning it.
  const signalHandlers = new Map();
  for (const sig of forwardedSignals()) {
    const handler = () => child.kill(sig);
    signalHandlers.set(sig, handler);
    process.on(sig, handler);
  }
  if (process.platform === "win32") {
    // Keep the wrapper alive on Ctrl-C / Ctrl-Break; the child, sharing
    // the console, receives them itself and decides when to exit.
    for (const sig of ["SIGINT", "SIGBREAK"]) {
      const handler = () => {};
      signalHandlers.set(sig, handler);
      process.on(sig, handler);
    }
  }

  function removeSignalHandlers() {
    for (const [sig, handler] of signalHandlers) {
      process.removeListener(sig, handler);
    }
  }

  child.on("error", (err) => {
    removeSignalHandlers();
    console.error(`govrun: failed to run binary at ${binaryPath}: ${err.message}`);
    process.exit(1);
  });

  child.on("exit", (code, signal) => {
    if (signal && process.platform !== "win32") {
      // Drop our own handlers first so re-raising the signal against
      // ourselves hits the default disposition (i.e. actually terminates
      // this process) instead of looping back into `handler` above.
      removeSignalHandlers();
      process.kill(process.pid, signal);
      // Re-raising should terminate the process via the signal's default
      // action. If something is still keeping the event loop alive a tick
      // later, fall back to the conventional 128+signum exit code so the
      // wrapper doesn't just hang.
      setImmediate(() => {
        const num = os.constants.signals[signal];
        process.exit(num ? 128 + num : 1);
      });
      return;
    }
    process.exit(code === null ? 1 : code);
  });
}

if (require.main === module) {
  main();
}

module.exports = { resolveBinaryPath, forwardedSignals, TARGET_MAP };
