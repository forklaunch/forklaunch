// Run the production bundler a generated TypeScript Dockerfile embeds, on the
// host, against an application checkout that is already installed and built.
//
//   node production_bundle.mjs DOCKERFILE APP_ROOT
//
// The Dockerfile carries the bundler and its plan as heredocs written to
// /forklaunch/; the plan names the workspace as /app/<modules>. Both are
// extracted, the workspace is pointed at APP_ROOT, and the bundler runs exactly
// as the image's `RUN node /forklaunch/production-build.mjs ...` step does.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const [dockerfile, appRoot] = process.argv.slice(2);
if (!dockerfile || !appRoot) {
  console.error('usage: production_bundle.mjs DOCKERFILE APP_ROOT');
  process.exit(2);
}
const docker = readFileSync(dockerfile, 'utf8');
const heredoc = (target) => {
  const start = `COPY <<"FORKLAUNCH_EOF" ${target}\n`;
  const at = docker.indexOf(start);
  if (at < 0) throw new Error(`${dockerfile} embeds no ${target}`);
  const body = docker.slice(at + start.length);
  return body.slice(0, body.indexOf('FORKLAUNCH_EOF\n'));
};

const plan = JSON.parse(heredoc('/forklaunch/production.json'));
if (!plan.workspace.startsWith('/app')) {
  throw new Error(`unexpected workspace ${plan.workspace}`);
}
plan.workspace = path.join(path.resolve(appRoot), plan.workspace.slice('/app'.length));

const directory = mkdtempSync(path.join(tmpdir(), 'fl-production-build-'));
try {
  const tool = path.join(directory, 'production-build.mjs');
  const planFile = path.join(directory, 'production.json');
  writeFileSync(tool, heredoc('/forklaunch/production-build.mjs'));
  writeFileSync(planFile, JSON.stringify(plan));
  execFileSync(process.execPath, [tool, planFile], {
    cwd: plan.workspace,
    stdio: 'inherit'
  });
} finally {
  rmSync(directory, { recursive: true, force: true });
}
