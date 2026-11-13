"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");

const path = require("node:path");
const fs = require("node:fs");
const os = require("node:os");
const http = require("node:http");

const {
  assertSafeUrl,
  redactUrl,
  download,
  findChecksum,
  resolveTarget,
  archiveName,
  binaryMemberName,
  installedBinaryName,
  makeExecutable,
  checkArchiveListingLine,
  checkArchiveNames,
} = require("../install.js");
const launcher = require("../bin/govrun.js");

/** Runs `fn` with `process.platform` / `process.arch` stubbed. */
function withPlatform(platform, arch, fn) {
  const saved = {
    platform: Object.getOwnPropertyDescriptor(process, "platform"),
    arch: Object.getOwnPropertyDescriptor(process, "arch"),
  };
  Object.defineProperty(process, "platform", { value: platform, configurable: true });
  Object.defineProperty(process, "arch", { value: arch, configurable: true });
  try {
    return fn();
  } finally {
    Object.defineProperty(process, "platform", saved.platform);
    Object.defineProperty(process, "arch", saved.arch);
  }
}

test("assertSafeUrl allows the release host allowlist over https", () => {
  assert.doesNotThrow(() => assertSafeUrl(new URL("https://github.com/x"), false));
  assert.doesNotThrow(() => assertSafeUrl(new URL("https://objects.githubusercontent.com/x"), false));
});

test("assertSafeUrl rejects non-https on an allowlisted host", () => {
  assert.throws(() => assertSafeUrl(new URL("http://github.com/x"), false));
});

test("assertSafeUrl rejects a host outside the allowlist even over https", () => {
  assert.throws(() => assertSafeUrl(new URL("https://evil.example.com/x"), false));
});

test("assertSafeUrl rejects 127.0.0.1 when allowLocal is false", () => {
  // This is the case that matters: a real install starts from the public
  // github.com base (allowLocal computed as false from that initial URL),
  // so a compromised or misbehaving redirect landing on 127.0.0.1 must
  // still be refused, not treated as trusted local test traffic.
  assert.throws(() => assertSafeUrl(new URL("http://127.0.0.1:9999/evil"), false));
  assert.throws(() => assertSafeUrl(new URL("https://127.0.0.1:9999/evil"), false));
});

test("assertSafeUrl allows 127.0.0.1 over http only when allowLocal is true", () => {
  assert.doesNotThrow(() => assertSafeUrl(new URL("http://127.0.0.1:9999/x"), true));
});

test("assertSafeUrl still rejects an untrusted host even when allowLocal is true", () => {
  // allowLocal only relaxes the 127.0.0.1 case; it's not a blanket bypass.
  assert.throws(() => assertSafeUrl(new URL("http://evil.example.com/x"), true));
});

test("findChecksum matches the exact archive filename", () => {
  const sums = "abc123  govrun-v0.1.0-aarch64-apple-darwin.tar.gz\ndef456  govrun-v0.1.0-x86_64-apple-darwin.tar.gz\n";
  assert.equal(findChecksum(sums, "govrun-v0.1.0-aarch64-apple-darwin.tar.gz"), "abc123");
  assert.equal(findChecksum(sums, "govrun-v0.1.0-x86_64-apple-darwin.tar.gz"), "def456");
  assert.equal(findChecksum(sums, "govrun-v0.1.0-does-not-exist.tar.gz"), null);
});

test("win32 resolves to the MSVC targets", () => {
  withPlatform("win32", "x64", () => assert.equal(resolveTarget(), "x86_64-pc-windows-msvc"));
  withPlatform("win32", "arm64", () => assert.equal(resolveTarget(), "aarch64-pc-windows-msvc"));
  withPlatform("win32", "ia32", () => assert.throws(() => resolveTarget(), /no prebuilt binary/));
});

test("win32 archive stays .tar.gz and carries govrun.exe", () => {
  withPlatform("win32", "x64", () => {
    const target = resolveTarget();
    assert.equal(archiveName("0.1.0", target), "govrun-v0.1.0-x86_64-pc-windows-msvc.tar.gz");
    assert.equal(binaryMemberName(), "govrun.exe");
    assert.equal(installedBinaryName(target), "govrun-x86_64-pc-windows-msvc.exe");
  });
  withPlatform("linux", "x64", () => {
    assert.equal(binaryMemberName(), "govrun");
    assert.equal(installedBinaryName(resolveTarget()), "govrun-x86_64-unknown-linux-gnu");
  });
});

test("chmod is skipped on win32 and runs elsewhere", () => {
  const calls = [];
  const chmod = (p, mode) => calls.push([p, mode]);
  withPlatform("win32", "x64", () => assert.equal(makeExecutable("x.exe", undefined, chmod), false));
  assert.deepEqual(calls, []);
  withPlatform("darwin", "arm64", () => assert.equal(makeExecutable("x", undefined, chmod), true));
  assert.deepEqual(calls, [["x", 0o755]]);
});

test("archive listing is matched by name for GNU tar and bsdtar", () => {
  const gnu = "-rwxr-xr-x runner/docker 4096 2026-09-23 10:00 govrun";
  const bsd = "-rwxr-xr-x  0 runneradmin 197121 4096 Sep 23 10:00 govrun.exe";
  assert.doesNotThrow(() => checkArchiveListingLine(gnu, "govrun"));
  assert.doesNotThrow(() => checkArchiveListingLine(bsd, "govrun.exe"));
  assert.throws(() => checkArchiveListingLine(bsd, "govrun"), /unexpected name/);
  assert.throws(() => checkArchiveListingLine("-rw-r--r-- 0 a b 1 Sep 23 10:00 dir/govrun.exe", "govrun.exe"), /unexpected name/);
  assert.throws(() => checkArchiveListingLine("lrwxr-xr-x 0 a b 0 Sep 23 10:00 govrun.exe -> /etc/passwd", "govrun.exe"), /not a regular file/);
});

test("launcher resolves the .exe on win32 and forwards no signals there", () => {
  const saved = process.env.GOVRUN_BINARY_PATH;
  delete process.env.GOVRUN_BINARY_PATH;
  try {
    withPlatform("win32", "arm64", () => {
      assert.equal(path.basename(launcher.resolveBinaryPath()), "govrun-aarch64-pc-windows-msvc.exe");
      assert.deepEqual(launcher.forwardedSignals(), []);
    });
    withPlatform("linux", "arm64", () => {
      assert.equal(path.basename(launcher.resolveBinaryPath()), "govrun-aarch64-unknown-linux-gnu");
      assert.deepEqual(launcher.forwardedSignals(), ["SIGINT", "SIGTERM", "SIGHUP"]);
    });
  } finally {
    if (saved !== undefined) process.env.GOVRUN_BINARY_PATH = saved;
  }
});

test("the plain archive listing is the binary plus at most the licence files", () => {
  assert.doesNotThrow(() => checkArchiveNames("govrun.exe\r\n", "govrun.exe"));
  assert.doesNotThrow(() => checkArchiveNames("govrun\n", "govrun"));
  assert.doesNotThrow(() => checkArchiveNames("govrun\nLICENSE\nNOTICE\nTHIRD-PARTY-NOTICES.md\n", "govrun"));
  assert.throws(() => checkArchiveNames("LICENSE\nNOTICE\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("govrun\nextra.sh\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("govrun\n../NOTICE\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("../x govrun.exe\n", "govrun.exe"), /must contain/);
  assert.throws(() => checkArchiveNames("./govrun\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("govrun\ngovrun\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("govrun\nLICENSE\nLICENSE\n", "govrun"), /must contain/);
  assert.throws(() => checkArchiveNames("", "govrun"), /must contain/);
});


/** Runs `fn(port)` against a loopback server that answers every request with `status`. */
async function withServer(status, fn) {
  const server = http.createServer((req, res) => {
    res.statusCode = status;
    res.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    return await fn(server.address().port);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
}

/** A fresh temp directory, removed after `fn`. */
async function withTempDir(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "govrun-install-test-"));
  try {
    return await fn(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test("a 404 says the release was not found at the host", async () => {
  await withServer(404, (port) =>
    withTempDir(async (dir) => {
      await assert.rejects(download(`http://127.0.0.1:${port}/v9.9.9/SHA256SUMS`, path.join(dir, "x"), "v9.9.9"), {
        message: `govrun: release v9.9.9 was not found at 127.0.0.1:${port} (not published yet, or the network blocks it)`,
      });
      assert.deepEqual(fs.readdirSync(dir), []);
    })
  );
});

test("a refused connection says the host could not be reached", async () => {
  // Take a free port, then close it so nothing listens there.
  const port = await withServer(200, async (p) => p);
  await withTempDir(async (dir) => {
    await assert.rejects(download(`http://127.0.0.1:${port}/v9.9.9/a.tar.gz`, path.join(dir, "x"), "v9.9.9"), (err) => {
      assert.match(err.message, new RegExp(`^govrun: could not reach 127\\.0\\.0\\.1:${port} \\(ECONNREFUSED\\)\\. If you are behind a proxy`));
      assert.match(err.message, /put the binary on your PATH$/);
      return true;
    });
  });
});

test("messages never carry the credentials of a URL", () => {
  const shown = redactUrl("https://user:secret@github.com/Secure-Vector/GovRun/releases/download/v1/x");
  assert.equal(shown, "https://github.com/Secure-Vector/GovRun/releases/download/v1/x");
  assert.throws(() => assertSafeUrl(new URL("http://user:secret@github.com/x"), false), (err) => !err.message.includes("secret"));
});
