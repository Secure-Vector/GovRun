#!/usr/bin/env node
"use strict";

const fs = require("fs");
const os = require("os");
const path = require("path");
const crypto = require("crypto");
const https = require("https");
const http = require("http");
const { spawnSync } = require("child_process");

const pkg = require("./package.json");

const TARGET_MAP = {
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "linux-x64": "x86_64-unknown-linux-gnu",
  "linux-arm64": "aarch64-unknown-linux-gnu",
  "win32-x64": "x86_64-pc-windows-msvc",
  "win32-arm64": "aarch64-pc-windows-msvc",
};

// Hosts govrun's release artifacts are allowed to be served from. A
// redirect (or the initial URL) landing anywhere else is refused. The one
// exception is 127.0.0.1, and only when the INSTALL itself started from a
// 127.0.0.1 base URL: see `allowLocal` in `download()`. That keeps a real
// install (which always starts from the public github.com base) from ever
// trusting a redirect that lands on localhost, while still letting this
// installer be pointed at a local test server via GOVRUN_RELEASE_BASE_URL
// without needing a certificate.
const ALLOWED_HOSTS = new Set(["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"]);
const LOCAL_HOSTS = new Set(["127.0.0.1"]);
const MAX_REDIRECTS = 5;
const IDLE_TIMEOUT_MS = 30000;
const OVERALL_TIMEOUT_MS = 300000;

function resolveTarget(platform = process.platform, arch = process.arch) {
  const key = `${platform}-${arch}`;
  const target = TARGET_MAP[key];
  if (!target) {
    throw new Error(
      `govrun has no prebuilt binary for platform "${platform}" arch "${arch}". ` +
        `Supported: ${Object.keys(TARGET_MAP).join(", ")}. ` +
        `Build from source instead: cargo install --path crates/govrun`
    );
  }
  return target;
}

/** The release archive name. `.tar.gz` on every platform (Windows 10
 * 1803+ ships `tar.exe`). */
function archiveName(version, target) {
  return `govrun-v${version}-${target}.tar.gz`;
}

/** The binary's name inside the release archive. */
function binaryMemberName(platform = process.platform) {
  return platform === "win32" ? "govrun.exe" : "govrun";
}

/** The installed binary's file name under `bin/`. */
function installedBinaryName(target, platform = process.platform) {
  return platform === "win32" ? `govrun-${target}.exe` : `govrun-${target}`;
}

/** Marks the installed binary executable; a no-op on Windows, which has no
 * mode bits. Returns whether chmod ran. */
function makeExecutable(filePath, platform = process.platform, chmod = fs.chmodSync) {
  if (platform === "win32") return false;
  chmod(filePath, 0o755);
  return true;
}

/** A URL for a message: any user name or password in it is dropped. */
function redactUrl(url) {
  try {
    const u = new URL(url);
    u.username = "";
    u.password = "";
    return u.href;
  } catch {
    return "<invalid URL>";
  }
}

/** The host (and port) of a URL, for a message; never carries credentials. */
function urlHost(url) {
  try {
    return new URL(url).host;
  } catch {
    return "<invalid URL>";
  }
}

/** The message for an HTTP 404 on a release file. */
function notFoundMessage(tag, host) {
  return `govrun: release ${tag} was not found at ${host} (not published yet, or the network blocks it)`;
}

/** The message for a connection that failed before any HTTP answer. */
function unreachableMessage(host, code) {
  return (
    `govrun: could not reach ${host} (${code}). If you are behind a proxy, download the archive ` +
    `from the releases page and put the binary on your PATH`
  );
}

/**
 * Rejects any URL that isn't either (a) https and on the release host
 * allowlist, or (b) host 127.0.0.1 with `allowLocal` true. `allowLocal`
 * must come from the INITIAL URL of a `download()` call, not be
 * recomputed per redirect hop: otherwise a compromised or misbehaving
 * public host could redirect a real install to 127.0.0.1 and have that
 * hop treated as trusted local test traffic.
 */
function assertSafeUrl(urlObj, allowLocal) {
  if (allowLocal && LOCAL_HOSTS.has(urlObj.hostname)) {
    return;
  }
  if (urlObj.protocol !== "https:") {
    throw new Error(`govrun: refusing to fetch a non-https URL: ${redactUrl(urlObj.href)}`);
  }
  if (!ALLOWED_HOSTS.has(urlObj.hostname)) {
    throw new Error(`govrun: refusing to fetch from an untrusted host: ${urlObj.hostname}`);
  }
}

/**
 * Downloads `initialUrl` to `destPath`, following redirects (capped, and
 * re-validated on every hop against the SAME `allowLocal` decision made
 * from the initial URL), writing atomically via a `.part` file that is
 * renamed into place only once the transfer finishes cleanly. Two timers
 * bound how long this can take: an idle timeout that fires if the socket
 * goes quiet, and a separate absolute timeout that caps total wall-clock
 * time even if bytes keep trickling in. `tag` names the release in the
 * not-found message.
 */
async function download(initialUrl, destPath, tag = "for this version") {
  const partPath = `${destPath}.part`;
  const allowLocal = LOCAL_HOSTS.has(new URL(initialUrl).hostname);
  let currentUrl = initialUrl;

  for (let attempt = 0; attempt <= MAX_REDIRECTS; attempt++) {
    const urlObj = new URL(currentUrl);
    assertSafeUrl(urlObj, allowLocal);
    const mod = urlObj.protocol === "http:" ? http : https;

    let outcome;
    try {
      outcome = await new Promise((resolve, reject) => {
        let settled = false;
        let overallTimer;
        const finish = (err, value) => {
          if (settled) return;
          settled = true;
          clearTimeout(overallTimer);
          if (err) reject(err);
          else resolve(value);
        };

        const req = mod.get(urlObj, (res) => {
          const status = res.statusCode || 0;

          if (status >= 300 && status < 400 && res.headers.location) {
            res.resume();
            finish(null, { redirect: new URL(res.headers.location, urlObj).href });
            return;
          }

          if (status === 404) {
            res.resume();
            finish(new Error(notFoundMessage(tag, urlHost(initialUrl))));
            return;
          }

          if (status !== 200) {
            res.resume();
            finish(new Error(`govrun: download failed: HTTP ${status} for ${redactUrl(currentUrl)}`));
            return;
          }

          const file = fs.createWriteStream(partPath);
          const settleFile = (err) => {
            if (err) finish(err);
            else finish(null, { done: true });
          };

          res.on("error", settleFile);
          file.on("error", settleFile);
          file.on("finish", () => file.close(() => settleFile(null)));
          res.pipe(file);
        });

        // A system error code (ENOTFOUND, ECONNREFUSED, ...) means the
        // host was never reached; the timers below raise their own errors.
        req.on("error", (err) =>
          finish(err && err.code ? new Error(unreachableMessage(urlObj.host, err.code)) : err)
        );

        // Idle timeout: fires if the socket goes quiet for this long, even
        // mid-transfer. This does NOT cap the total download time on its
        // own (a slow-but-steady transfer keeps resetting it), which is
        // why there's also an absolute overall timer below.
        req.setTimeout(IDLE_TIMEOUT_MS, () => {
          req.destroy(new Error(`govrun: download idle for ${IDLE_TIMEOUT_MS}ms, aborting: ${redactUrl(currentUrl)}`));
        });

        // Absolute overall timeout: caps total wall-clock time regardless
        // of ongoing activity.
        overallTimer = setTimeout(() => {
          req.destroy(new Error(`govrun: download exceeded the overall ${OVERALL_TIMEOUT_MS}ms time limit: ${redactUrl(currentUrl)}`));
        }, OVERALL_TIMEOUT_MS);
      });
    } catch (err) {
      await fs.promises.unlink(partPath).catch(() => {});
      throw err;
    }

    if (outcome.redirect) {
      currentUrl = outcome.redirect;
      continue;
    }

    await fs.promises.rename(partPath, destPath);
    return;
  }

  await fs.promises.unlink(partPath).catch(() => {});
  throw new Error(`govrun: too many redirects fetching ${redactUrl(initialUrl)}`);
}

async function fetchText(url, workDir, name, tag) {
  const dest = path.join(workDir, name);
  await download(url, dest, tag);
  return fs.promises.readFile(dest, "utf8");
}

function sha256File(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("sha256");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("end", () => resolve(hash.digest("hex")));
    stream.on("error", reject);
  });
}

function findChecksum(sumsText, fileName) {
  const lines = sumsText
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
  for (const line of lines) {
    const parts = line.split(/\s+/);
    if (parts.length < 2) continue;
    const hex = parts[0];
    let name = parts[parts.length - 1];
    if (name.startsWith("*")) name = name.slice(1);
    if (name === fileName) return hex;
  }
  return null;
}

/**
 * Checks one `tar -tvzf` listing line (GNU tar or bsdtar, whose columns
 * differ) names a regular file called exactly `expectedName`: matched by
 * the name at the end of the line, not by column position.
 */
function checkArchiveListingLine(line, expectedName) {
  if (!line.startsWith("-")) {
    throw new Error(`govrun: release archive entry is not a regular file: ${line}`);
  }
  if (line.includes(" -> ") || !line.endsWith(` ${expectedName}`)) {
    const name = line.split(/\s+/).pop();
    throw new Error(`govrun: release archive entry has an unexpected name: ${name}`);
  }
}

/** Licence files a release archive carries next to the binary. */
const ARCHIVE_EXTRAS = ["LICENSE", "NOTICE", "THIRD-PARTY-NOTICES.md"];

/**
 * Lists the archive's members with `tar -tvzf` and requires: the binary
 * (`govrun`, `govrun.exe` on Windows) exactly once, plus at most the
 * licence files in ARCHIVE_EXTRAS, each a regular file with no path
 * separators and no symlink flag. Runs before extraction so a malicious or
 * malformed archive is rejected outright rather than partially unpacked.
 * tar runs in the archive's directory with a relative name, so a Windows
 * drive letter is never read as a remote host.
 */
function validateSingleFileArchive(archivePath, expectedName = binaryMemberName()) {
  const run = (flags) =>
    spawnSync("tar", [flags, path.basename(archivePath)], {
      encoding: "utf8",
      cwd: path.dirname(archivePath),
    });
  const result = run("-tvzf");
  if (result.status !== 0) {
    throw new Error(`govrun: failed to list release archive contents: ${result.stderr || result.status}`);
  }
  const lines = result.stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  // The plain listing carries only member names, so it can be compared
  // exactly; the verbose one is checked line by line for type and name.
  const names = run("-tzf");
  if (names.status !== 0) {
    throw new Error(`govrun: failed to list release archive contents: ${names.stderr || names.status}`);
  }
  const listed = names.stdout.split(/\r?\n/).filter((l) => l !== "");
  checkArchiveNames(names.stdout, expectedName);
  if (lines.length !== listed.length) {
    throw new Error(`govrun: release archive listing is inconsistent (${lines.length} vs ${listed.length})`);
  }
  for (const line of lines) {
    const name = line.split(/\s+/).pop();
    checkArchiveListingLine(line, ARCHIVE_EXTRAS.includes(name) ? name : expectedName);
  }
}

/**
 * Requires a `tar -tzf` listing to hold `expectedName` exactly once and
 * nothing else but the licence files in ARCHIVE_EXTRAS, each at most once.
 */
function checkArchiveNames(listing, expectedName) {
  const lines = listing.split(/\r?\n/).filter((l) => l !== "");
  const allowed = new Set([expectedName, ...ARCHIVE_EXTRAS]);
  const seen = new Set(lines);
  if (
    seen.size !== lines.length ||
    !seen.has(expectedName) ||
    lines.some((l) => !allowed.has(l))
  ) {
    throw new Error(
      `govrun: release archive must contain ${expectedName} and at most ${ARCHIVE_EXTRAS.join(", ")}, found: ${JSON.stringify(lines)}`
    );
  }
}

async function main() {
  if (process.env.GOVRUN_SKIP_DOWNLOAD === "1") {
    console.log("govrun: GOVRUN_SKIP_DOWNLOAD=1, skipping binary download.");
    return;
  }

  const binDir = path.join(__dirname, "bin");
  fs.mkdirSync(binDir, { recursive: true });

  if (process.env.GOVRUN_BINARY_PATH) {
    const src = process.env.GOVRUN_BINARY_PATH;
    if (!fs.existsSync(src)) {
      throw new Error(`GOVRUN_BINARY_PATH does not exist: ${src}`);
    }
    const target = resolveTarget();
    const dest = path.join(binDir, installedBinaryName(target));
    fs.copyFileSync(src, dest);
    makeExecutable(dest);
    console.log(`govrun: installed local dev binary from ${src} to ${dest}`);
    return;
  }

  const target = resolveTarget();
  const version = pkg.version;
  const archive = archiveName(version, target);
  const baseUrl = process.env.GOVRUN_RELEASE_BASE_URL || "https://github.com/Secure-Vector/GovRun/releases/download";
  const tag = `v${version}`;
  const releaseBase = `${baseUrl}/${tag}`;
  const archiveUrl = `${releaseBase}/${archive}`;
  // SHA256SUMS is fetched over the same TLS channel (or, in local test
  // mode, the same loopback connection) and the same host allowlist as the
  // archive itself: there's no separate signature on the checksums file.
  // The trust anchor here is entirely the allowlisted host (github.com's
  // release assets), not the checksum mechanism in isolation.
  const sumsUrl = `${releaseBase}/SHA256SUMS`;

  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), "govrun-install-"));
  try {
    const archivePath = path.join(workDir, archive);

    console.log(`govrun: downloading ${redactUrl(archiveUrl)}`);
    await download(archiveUrl, archivePath, tag);

    console.log(`govrun: downloading ${redactUrl(sumsUrl)}`);
    const sumsText = await fetchText(sumsUrl, workDir, "SHA256SUMS", tag);
    const expected = findChecksum(sumsText, archive);
    if (!expected) {
      throw new Error(`govrun: SHA256SUMS has no entry for ${archive}, aborting install`);
    }
    const actual = await sha256File(archivePath);
    if (actual.toLowerCase() !== expected.toLowerCase()) {
      throw new Error(
        `govrun: checksum mismatch for ${archive}: expected ${expected}, got ${actual}. Aborting install.`
      );
    }
    console.log("govrun: checksum verified.");

    validateSingleFileArchive(archivePath);

    const extractDir = fs.mkdtempSync(path.join(os.tmpdir(), "govrun-extract-"));
    try {
      const extract = spawnSync("tar", ["-xzf", archive, "-C", extractDir, binaryMemberName()], {
        stdio: "inherit",
        cwd: workDir,
      });
      if (extract.status !== 0) {
        throw new Error("govrun: failed to extract downloaded archive with tar");
      }
      const member = binaryMemberName();
      const extractedBinary = path.join(extractDir, member);
      const stat = fs.lstatSync(extractedBinary, { throwIfNoEntry: false });
      if (!stat || !stat.isFile()) {
        throw new Error(`govrun: extracted archive did not contain a regular file named ${member}`);
      }
      const targetPath = path.join(binDir, installedBinaryName(target));
      fs.copyFileSync(extractedBinary, targetPath);
      makeExecutable(targetPath);
      console.log(`govrun: installed to ${targetPath}`);
    } finally {
      fs.rmSync(extractDir, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
}

if (require.main === module) {
  main().catch((err) => {
    console.error(err.message || err);
    process.exit(1);
  });
}

module.exports = {
  assertSafeUrl,
  redactUrl,
  notFoundMessage,
  unreachableMessage,
  download,
  fetchText,
  sha256File,
  findChecksum,
  validateSingleFileArchive,
  checkArchiveListingLine,
  checkArchiveNames,
  ARCHIVE_EXTRAS,
  resolveTarget,
  archiveName,
  binaryMemberName,
  installedBinaryName,
  makeExecutable,
  TARGET_MAP,
  main,
};
