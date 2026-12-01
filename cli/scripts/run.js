#!/usr/bin/env node
// `npx -y forklaunch@<version> <args>` runs exactly CLI v<version>.
//
// The binary for this package's version is kept in
// ~/.forklaunch/versions/<version>/, downloaded and sha256-verified on first
// use (see verify.js), so an MCP client configured with
// `npx -y forklaunch@<cli_version> mcp` gets the skills of that version, not
// of whatever `forklaunch` happens to be on PATH.
//
// stdout belongs to the CLI (it may be speaking MCP); this script only
// writes to stderr.

const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { artifactNameFor, installVerifiedBinary } = require("./verify");

const VERSION = require("../package.json").version;

function versionedBinaryPath(version, home) {
  const name = process.platform === "win32" ? "forklaunch.exe" : "forklaunch";
  return path.join(home || os.homedir(), ".forklaunch", "versions", version, name);
}

async function main() {
  if (!/^\d+\.\d+\.\d+$/.test(VERSION)) {
    throw new Error(`this package has no release version (${VERSION})`);
  }
  const binary = versionedBinaryPath(VERSION);
  if (!fs.existsSync(binary)) {
    process.stderr.write(`Fetching forklaunch v${VERSION}...\n`);
    await installVerifiedBinary(
      VERSION,
      artifactNameFor(process.platform, process.arch),
      binary
    );
  }
  const child = spawn(binary, process.argv.slice(2), { stdio: "inherit" });
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
    process.on(signal, () => child.kill(signal));
  }
  child.on("error", (err) => {
    process.stderr.write(`forklaunch: ${err.message}\n`);
    process.exit(1);
  });
  child.on("exit", (code, signal) => {
    if (signal) process.kill(process.pid, signal);
    else process.exit(code === null ? 1 : code);
  });
}

if (require.main === module) {
  main().catch((err) => {
    process.stderr.write(`forklaunch: ${err.message}\n`);
    process.exit(1);
  });
}

module.exports = { versionedBinaryPath };
