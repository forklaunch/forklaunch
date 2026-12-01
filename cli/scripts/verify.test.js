// node --test cli/scripts/verify.test.js
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const { EventEmitter } = require("node:events");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { Readable } = require("node:stream");
const { test } = require("node:test");

const {
  artifactNameFor,
  expectedDigest,
  installVerifiedBinary,
  packagedDigest,
} = require("./verify");
const { versionedBinaryPath } = require("./run");

const sha = (s) => crypto.createHash("sha256").update(s).digest("hex");

/** A fake https.get serving `routes[url]` = { status, body, location }. */
function fakeGet(routes) {
  const calls = [];
  const get = (url, _opts, cb) => {
    calls.push(String(url));
    const route = routes[String(url)] || { status: 404, body: "" };
    const req = new EventEmitter();
    req.destroy = (err) => err && req.emit("error", err);
    setImmediate(() => {
      const res = Readable.from(route.body ? [Buffer.from(route.body)] : []);
      res.statusCode = route.status;
      res.statusMessage = "x";
      res.headers = route.location ? { location: route.location } : {};
      res.setEncoding = Readable.prototype.setEncoding;
      cb(res);
    });
    return req;
  };
  return { get, calls };
}

function tmp() {
  return fs.mkdtempSync(path.join(os.tmpdir(), "fl-verify-test-"));
}

function checksums(dir, map) {
  const file = path.join(dir, "checksums.json");
  fs.writeFileSync(file, JSON.stringify(map));
  return file;
}

const ART = "forklaunch-linux-x86_64";
const URL_ = "https://github.com/forklaunch/forklaunch-js/releases/download/cli-v1.2.3/forklaunch-linux-x86_64";
const API = "https://api.github.com/repos/forklaunch/forklaunch-js/releases/tags/cli-v1.2.3";

test("artifact names match the release assets", () => {
  assert.equal(artifactNameFor("darwin", "arm64"), "forklaunch-darwin-aarch64");
  assert.equal(artifactNameFor("linux", "x64"), "forklaunch-linux-x86_64");
  assert.equal(artifactNameFor("win32", "x64"), "forklaunch-windows-x86_64.exe");
  assert.throws(() => artifactNameFor("aix", "ppc"));
});

test("packaged checksums win and are validated", () => {
  const dir = tmp();
  assert.equal(packagedDigest(ART, checksums(dir, { [ART]: sha("x") })), sha("x"));
  assert.equal(packagedDigest(ART, checksums(dir, { [ART]: "short" })), null);
  assert.equal(packagedDigest(ART, path.join(dir, "missing.json")), null);
});

test("falls back to the GitHub release digest, and refuses without one", async () => {
  const dir = tmp();
  const none = path.join(dir, "none.json");
  const ok = fakeGet({
    [API]: { status: 200, body: JSON.stringify({ assets: [{ name: ART, digest: `sha256:${sha("bin")}` }] }) },
  });
  assert.deepEqual(await expectedDigest("1.2.3", ART, { checksumsPath: none, get: ok.get }), {
    sha256: sha("bin"),
    source: "GitHub release digest",
  });
  const nullDigest = fakeGet({ [API]: { status: 200, body: JSON.stringify({ assets: [{ name: ART, digest: null }] }) } });
  await assert.rejects(expectedDigest("1.2.3", ART, { checksumsPath: none, get: nullDigest.get }), /unverified/);
  const limited = fakeGet({ [API]: { status: 403, body: "rate limited" } });
  await assert.rejects(expectedDigest("1.2.3", ART, { checksumsPath: none, get: limited.get }), /unverified/);
});

test("installs a matching binary, following a redirect", async () => {
  const dir = tmp();
  const dest = path.join(dir, "bin", "forklaunch");
  const f = fakeGet({
    [URL_]: { status: 302, location: "https://objects.example.com/blob" },
    "https://objects.example.com/blob": { status: 200, body: "the-real-binary" },
  });
  await installVerifiedBinary("1.2.3", ART, dest, {
    checksumsPath: checksums(dir, { [ART]: sha("the-real-binary") }),
    get: f.get,
    log: () => {},
  });
  assert.equal(fs.readFileSync(dest, "utf8"), "the-real-binary");
  if (process.platform !== "win32") assert.equal(fs.statSync(dest).mode & 0o111, 0o111);
  assert.deepEqual(fs.readdirSync(path.dirname(dest)), ["forklaunch"]);
});

test("refuses a tampered binary and leaves nothing runnable behind", async () => {
  const dir = tmp();
  const dest = path.join(dir, "bin", "forklaunch");
  const f = fakeGet({ [URL_]: { status: 200, body: "tampered" } });
  await assert.rejects(
    installVerifiedBinary("1.2.3", ART, dest, {
      checksumsPath: checksums(dir, { [ART]: sha("the-real-binary") }),
      get: f.get,
      log: () => {},
    }),
    /does not match the released/
  );
  assert.equal(fs.existsSync(dest), false);
  assert.deepEqual(fs.readdirSync(path.dirname(dest)), []);
});

test("refuses a redirect off HTTPS", async () => {
  const dir = tmp();
  const f = fakeGet({ [URL_]: { status: 302, location: "http://plain.example.com/blob" } });
  await assert.rejects(
    installVerifiedBinary("1.2.3", ART, path.join(dir, "forklaunch"), {
      checksumsPath: checksums(dir, { [ART]: sha("x") }),
      get: f.get,
      log: () => {},
    }),
    /non-HTTPS/
  );
});

test("npx runs a per-version binary path", () => {
  const p = versionedBinaryPath("1.2.3", "/home/u");
  assert.ok(p.startsWith(path.join("/home/u", ".forklaunch", "versions", "1.2.3")));
});
