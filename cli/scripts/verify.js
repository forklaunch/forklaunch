// Shared by install.js (postinstall) and run.js (`npx forklaunch@<version>`):
// download the released CLI binary for this package version and refuse it
// unless its sha256 is the released one.
//
// Where the expected digest comes from, in order:
//   1. scripts/checksums.json, written by the CLI release workflow from the
//      very binaries it uploads, and shipped inside this npm package (so npm's
//      own package integrity covers it);
//   2. the digest GitHub computed when the release asset was uploaded
//      (release API `assets[].digest`), for packages published before
//      checksums.json existed.
// With neither, nothing is installed or run.
//
// Logs go to stderr only: run.js may be serving MCP over stdout.

const crypto = require("crypto");
const fs = require("fs");
const https = require("https");
const path = require("path");

const GITHUB_REPO = "forklaunch/forklaunch-js";
const MAX_BINARY_BYTES = 256 * 1024 * 1024;
const MAX_REDIRECTS = 5;
const TIMEOUT_MS = 120000;

function artifactNameFor(platform, arch) {
  if (platform === "darwin") {
    return arch === "arm64"
      ? "forklaunch-darwin-aarch64"
      : "forklaunch-darwin-x86_64";
  }
  if (platform === "linux") {
    return arch === "arm64"
      ? "forklaunch-linux-aarch64"
      : "forklaunch-linux-x86_64";
  }
  if (platform === "win32") return "forklaunch-windows-x86_64.exe";
  throw new Error(`Unsupported platform: ${platform} ${arch}`);
}

function releaseUrl(version, artifact) {
  return `https://github.com/${GITHUB_REPO}/releases/download/cli-v${version}/${artifact}`;
}

/** The digest checksums.json records for `artifact`, if this package has one. */
function packagedDigest(artifact, checksumsPath) {
  const file = checksumsPath || path.join(__dirname, "checksums.json");
  let parsed;
  try {
    parsed = JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (e) {
    return null;
  }
  const digest = parsed && parsed[artifact];
  return typeof digest === "string" && /^[0-9a-f]{64}$/.test(digest)
    ? digest
    : null;
}

function getJson(url, get) {
  return new Promise((resolve, reject) => {
    const request = get(
      url,
      {
        headers: {
          accept: "application/vnd.github+json",
          "user-agent": "forklaunch-npm-installer",
        },
        timeout: 15000,
      },
      (response) => {
        if (
          response.statusCode >= 300 &&
          response.statusCode < 400 &&
          response.headers.location
        ) {
          response.resume();
          getJson(response.headers.location, get).then(resolve, reject);
          return;
        }
        if (response.statusCode !== 200) {
          response.resume();
          reject(new Error(`GitHub answered ${response.statusCode}`));
          return;
        }
        let body = "";
        response.setEncoding("utf8");
        response.on("data", (c) => {
          body += c;
          if (body.length > 4 * 1024 * 1024) request.destroy();
        });
        response.on("end", () => {
          try {
            resolve(JSON.parse(body));
          } catch (e) {
            reject(e);
          }
        });
      }
    );
    request.on("timeout", () => request.destroy(new Error("timed out")));
    request.on("error", reject);
  });
}

/** sha256 the binary must have, or throw. */
async function expectedDigest(version, artifact, options) {
  const opts = options || {};
  const packaged = packagedDigest(artifact, opts.checksumsPath);
  if (packaged) return { sha256: packaged, source: "package checksums" };
  let release;
  try {
    release = await getJson(
      `https://api.github.com/repos/${GITHUB_REPO}/releases/tags/cli-v${version}`,
      opts.get || https.get
    );
  } catch (e) {
    throw new Error(
      `could not read the published checksum for forklaunch v${version} (${e.message}); refusing to install an unverified binary`
    );
  }
  const asset = (release.assets || []).find((a) => a && a.name === artifact);
  const digest =
    asset && typeof asset.digest === "string"
      ? asset.digest.replace(/^sha256:/, "")
      : "";
  if (!/^[0-9a-f]{64}$/.test(digest)) {
    throw new Error(
      `forklaunch v${version} has no published sha256 for ${artifact}; refusing to install an unverified binary`
    );
  }
  return { sha256: digest, source: "GitHub release digest" };
}

/** Stream `url` (following redirects) into `dest`, returning its sha256. */
function downloadTo(url, dest, options) {
  const opts = options || {};
  const get = opts.get || https.get;
  const onProgress = opts.onProgress || (() => {});
  return new Promise((resolve, reject) => {
    const attempt = (current, redirects) => {
      const request = get(current, { agent: false, timeout: TIMEOUT_MS }, (response) => {
        if (
          response.statusCode >= 300 &&
          response.statusCode < 400 &&
          response.headers.location
        ) {
          response.resume();
          if (redirects >= MAX_REDIRECTS) {
            reject(new Error("too many redirects"));
            return;
          }
          const next = new URL(response.headers.location, current);
          if (next.protocol !== "https:") {
            reject(new Error("refusing a non-HTTPS redirect"));
            return;
          }
          attempt(next.toString(), redirects + 1);
          return;
        }
        if (response.statusCode !== 200) {
          response.resume();
          reject(
            new Error(
              `Failed to download: ${response.statusCode} - ${response.statusMessage}`
            )
          );
          return;
        }
        const total = parseInt(response.headers["content-length"], 10);
        const hash = crypto.createHash("sha256");
        const out = fs.createWriteStream(dest, { mode: 0o600 });
        let size = 0;
        response.on("data", (chunk) => {
          size += chunk.length;
          if (size > MAX_BINARY_BYTES) {
            response.destroy(new Error("download is larger than any CLI release"));
            return;
          }
          hash.update(chunk);
          onProgress(size, total);
        });
        response.on("error", (err) => {
          out.destroy();
          reject(err);
        });
        out.on("error", reject);
        out.on("finish", () => resolve(hash.digest("hex")));
        response.pipe(out);
      });
      request.on("timeout", () => request.destroy(new Error("download timed out")));
      request.on("error", reject);
    };
    attempt(url, 0);
  });
}

/**
 * Download the released binary for `version` to `finalPath`, verified. The
 * bytes land in a private file next to it and are renamed into place only
 * after the digest matches, so a mismatching or partial download is never
 * left where it could be run.
 */
async function installVerifiedBinary(version, artifact, finalPath, options) {
  const opts = options || {};
  const log = opts.log || ((m) => process.stderr.write(`${m}\n`));
  const expected = await expectedDigest(version, artifact, opts);
  const dir = path.dirname(finalPath);
  fs.mkdirSync(dir, { recursive: true });
  const staging = fs.mkdtempSync(path.join(dir, ".download-"));
  const staged = path.join(staging, path.basename(finalPath));
  try {
    const actual = await downloadTo(
      opts.url || releaseUrl(version, artifact),
      staged,
      opts
    );
    if (actual !== expected.sha256) {
      throw new Error(
        `forklaunch v${version} (${artifact}) sha256 ${actual} does not match the released ${expected.sha256}; not installed`
      );
    }
    fs.chmodSync(staged, 0o755);
    fs.renameSync(staged, finalPath);
    log(`forklaunch v${version} sha256 verified (${expected.source})`);
  } finally {
    fs.rmSync(staging, { recursive: true, force: true });
  }
}

module.exports = {
  artifactNameFor,
  downloadTo,
  expectedDigest,
  installVerifiedBinary,
  packagedDigest,
  releaseUrl,
};
