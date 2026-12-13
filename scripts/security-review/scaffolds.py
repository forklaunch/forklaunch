"""Exercise the actual CLI and generated packages using only local fixture data."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = """
id = "test-id"
cli_version = "0.0.0"
app_name = "test-app"
modules_path = "src/modules"
app_description = "test"
linter = "eslint"
formatter = "prettier"
validator = "zod"
http_framework = "express"
runtime = "node"
author = "test"
license = "MIT"

[project_peer_topology]

[[projects]]
description = "Test fixture"
name = "billing"
type = "Service"
[[projects]]
description = "Test fixture"
name = "sandbox"
type = "Service"
variant = "agent"
[[projects]]
description = "Test fixture"
name = "shared"
type = "Library"
"""

STDIO_TEST = """
import assert from 'node:assert/strict';
import test from 'node:test';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

test('a new server has no tools over stdio', async () => {
  const client = new Client({ name: 'local-test', version: '0.1.0' });
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: ['dist/stdio.js']
  });
  try {
    await client.connect(transport);
    assert.deepEqual((await client.listTools()).tools, []);
  } finally {
    await client.close();
  }
});
"""


def require(ok):
    if not ok:
        raise ValueError("scaffold regression")


def smoke(kind, binary, modules, root):
    home, app = root / "home", root / "fixture app"
    home.mkdir()
    manifest = app / ".forklaunch" / "manifest.toml"
    manifest.parent.mkdir(parents=True)
    manifest.write_text(MANIFEST)
    env = {"HOME": str(home), "CI": "1", "PATH": os.environ["PATH"]}

    def run(*args, cwd=app):
        return subprocess.run(args, cwd=cwd, env=env, timeout=45, capture_output=True,
                              stdin=subprocess.DEVNULL, text=True)

    def invoke(name, *options, command="init", good=True):
        process = run(binary, command, kind, name, *options)
        require((process.returncode == 0) == good)
        return process.stdout

    name = f"billing-{kind}"
    service = ["--service", "billing"]
    for flag, command in [("--dryrun", "init"), ("--dry-run", "add")]:
        require("Would create" in invoke(name, *service, flag, command=command))
    for args in [
        [name], ["shared", *service], [name, "-s", "unknown"], [name, "-s", "shared"],
        [name, "-s", "sandbox"], [name, *service, "--language", "rust"],
        [name, *service, "-p", "missing"], ["../invalid", *service],
    ]:
        invoke(*args, good=False)
    require(list(app.iterdir()) == [manifest.parent] and not (root / "invalid").exists())

    old = app / "old"
    old.symlink_to(app / "missing", target_is_directory=True)
    invoke("old", *service, good=False)
    require(old.is_symlink() and not (app / "missing").exists())
    dest = app / name
    invoke(name, *service, "-p", app, "--language", "typescript")
    files = {p.name: p.read_bytes() for p in dest.iterdir()}
    invoke(name, *service, good=False)
    require({p.name: p.read_bytes() for p in dest.iterdir()} == files)
    with ThreadPoolExecutor(max_workers=2) as pool:
        attempts = [pool.submit(run, binary, "init", kind, "race", *service) for _ in range(2)]
        require(sorted(task.result().returncode for task in attempts) == [0, 1])
    require(manifest.read_text() == MANIFEST)

    package = json.loads(files["package.json"])
    require(package["private"] is True and package["name"] == name)
    expected = {"@modelcontextprotocol/sdk", "zod"} if kind == "mcp" else set()
    require(set(package.get("dependencies", {})) == expected)
    expected.add("typescript")
    for dependency in expected:
        source = modules / dependency
        version = json.loads((source / "package.json").read_text())["version"]
        group = "devDependencies" if dependency == "typescript" else "dependencies"
        require(version == package[group][dependency])
        link = app / "node_modules" / dependency
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(source, target_is_directory=True)
    compiler = modules / "typescript/bin/tsc"
    run("node", compiler, "-p", "tsconfig.json", cwd=dest).check_returncode()
    tests = ["smoke.test.mjs"]
    if kind == "mcp":
        (dest / "stdio.test.mjs").write_text(STDIO_TEST)
        tests.append("stdio.test.mjs")
    result = run("node", "--test", "--test-reporter=tap", *tests, cwd=dest)
    result.check_returncode()
    for field in ("tests", "pass"):
        require(re.search(rf"^# {field} {len(tests)}$", result.stdout, re.MULTILINE))
    print(f"{len(tests)} generated tests passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=["sdk", "mcp"])
    parser.add_argument("--binary", type=Path, default=ROOT / "cli/target/debug/forklaunch")
    parser.add_argument("--modules", type=Path, default=ROOT / "framework/core/node_modules")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        smoke(args.kind, args.binary.resolve(), args.modules.resolve(), Path(directory))
