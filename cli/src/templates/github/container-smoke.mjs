// Build one application Dockerfile and run every long-running process that
// uses its image the way docker-compose.yaml runs it: with the PostgreSQL,
// Redis, provisioning and migration jobs it depends on, under a Compose
// project of its own (no fixed container names, host ports or networks, so it
// never meets a local stack). Each process that publishes a port must serve
// health and OpenAPI, and MCP where it enables it; the others must stay up.
// Settings come from docker-compose.yaml and the git-ignored .env beside it
// (`forklaunch environment sync` writes the generated local values first).
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';

const [dockerfile] = process.argv.slice(2);
assert.ok(dockerfile, 'Usage: node .github/scripts/container-smoke.mjs <Dockerfile>');
// A `docker login public.ecr.aws` whose 12-hour token expired fails every
// pull of the public base images (403 / denied / unauthorized), while an
// anonymous pull works. Only a line naming the registry and the refusal
// together counts: BuildKit prints `load metadata for public.ecr.aws/...` even
// when another registry is the one refusing.
const EXPIRED_LOGIN = 'Docker has an expired login for public.ecr.aws; our base images are public, so run: docker logout public.ecr.aws';
const authFailure = line => /authorization token has expired|403 forbidden|401 unauthorized|unauthorized:|failed to authorize|pull access denied/i.test(line) ||
  /(?<!permission )denied:/i.test(line);
const staleLogin = log => log.split('\n').some(line => line.includes('public.ecr.aws') && authFailure(line)) ||
  (/authorization token has expired/i.test(log) && log.includes('public.ecr.aws') && !log.includes('.dkr.ecr.'));
const run = (command, args, options = {}) => {
  try {
    return (execFileSync(command, args, {encoding: 'utf8', ...options}) ?? '').trim();
  } catch (error) {
    if (staleLogin(String(error.stderr ?? ''))) console.error(EXPIRED_LOGIN);
    throw error;
  }
};
// `docker build` with its output streamed as usual and its stderr kept to
// recognise the expired login.
const build = (args) => new Promise((resolve, reject) => {
  const child = spawn('docker', args, {stdio: ['ignore', 'inherit', 'pipe']});
  let tail = '';
  child.stderr.on('data', chunk => {
    process.stderr.write(chunk);
    tail = (tail + chunk).slice(-65536);
  });
  child.on('error', reject);
  child.on('close', code => {
    if (code === 0) return resolve();
    if (staleLogin(tail)) console.error(EXPIRED_LOGIN);
    reject(new Error(`docker ${args[0]} exited with ${code}`));
  });
});
const docker = (...args) => run('docker', args);
const compose = JSON.parse(run('docker', ['compose', 'config', '--format', 'json',
  '--no-interpolate', '--no-env-resolution', '--no-path-resolution']));
const services = Object.entries(compose.services ?? {});
const built = services.filter(([, service]) => service.build && service.image &&
  path.normalize(service.build.dockerfile ?? 'Dockerfile') === path.normalize(dockerfile));
const images = new Set(built.map(([, service]) => service.image));
const tag = [...images][0] ?? `forklaunch-ci/${dockerfile.toLowerCase().replace(/[^a-z0-9]+/g, '-')}:local`;
await build(['build', '--progress=plain', '-f', dockerfile, '-t', tag, '.']);
for (const image of images) if (image !== tag) docker('tag', tag, image);

// One-shot jobs (migrations, provisioning, seeds) declare `restart: "no"`.
const oneShot = service => service.restart === 'no' || service.restart === false;
const targets = services.filter(([, service]) => images.has(service.image) && !oneShot(service));
if (!targets.length) {
  console.log(`PASS ${dockerfile}: image built; no long-running process uses it`);
  process.exit(0);
}
const containerPort = service => {
  const port = service.ports?.[0];
  return port && Number(typeof port === 'object' ? port.target : String(port).split(':').at(-1));
};

const project = `forklaunch-smoke-${process.pid}`;
const directory = mkdtempSync(path.join(tmpdir(), 'forklaunch-smoke-'));
const override = path.join(directory, 'compose.override.yaml');
const lines = ['services:'];
for (const [name, service] of services) {
  lines.push(`  ${JSON.stringify(name)}:`, '    container_name: !reset null');
  const port = targets.some(([target]) => target === name) && containerPort(service);
  lines.push(port ? `    ports: !override ["127.0.0.1::${port}"]` : '    ports: !reset []');
}
const networks = Object.entries(compose.networks ?? {}).filter(([, network]) => network?.name);
if (networks.length) {
  lines.push('networks:');
  for (const [key] of networks) lines.push(`  ${JSON.stringify(key)}:`, `    name: ${project}-${key}`);
}
writeFileSync(override, lines.join('\n') + '\n');
// The file `docker compose` finds by itself, then the override on top.
const composeFiles = (process.env.COMPOSE_FILE?.split(path.delimiter) ??
  [['compose.yaml', 'compose.yml', 'docker-compose.yaml', 'docker-compose.yml'].find(existsSync)])
  .flatMap(file => ['-f', file]);
const inProject = (...args) => run('docker', ['compose', '-p', project, ...composeFiles, '-f', override, ...args]);

// Streamable HTTP MCP: the reply is JSON or a server-sent event stream; a
// session id from `initialize` goes with every later request.
let mcpSession;
async function rpc(base, method, params = {}) {
  const response = await fetch(`${base}/mcp`, {method: 'POST', signal: AbortSignal.timeout(10_000),
    headers: {'content-type': 'application/json', accept: 'application/json, text/event-stream',
      ...(mcpSession ? {'mcp-session-id': mcpSession} : {})},
    body: JSON.stringify({jsonrpc: '2.0', id: 1, method, params})});
  const text = await response.text();
  assert.equal(response.status, 200, text);
  mcpSession = response.headers.get('mcp-session-id') ?? mcpSession;
  const data = text.split('\n').filter(line => line.startsWith('data:')).at(-1);
  const body = JSON.parse(data ? data.slice(5) : text);
  assert.ok(!body.error, JSON.stringify(body.error));
  return body.result;
}

const state = name => {
  const id = inProject('ps', '-a', '-q', name);
  assert.ok(id, `${name} was not created`);
  const [running, restarts, exitCode] = docker('inspect', '--format',
    '{{.State.Running}} {{.RestartCount}} {{.State.ExitCode}}', id.split('\n')[0]).split(' ');
  return {running: running === 'true', restarts: Number(restarts), exitCode};
};
const assertUp = name => {
  const {running, restarts, exitCode} = state(name);
  assert.ok(running && restarts === 0, `${name} is not running (exit ${exitCode}, ${restarts} restarts)`);
};

let failed = true;
try {
  // Infrastructure the processes depend on (PostgreSQL, Redis, ...) is up and
  // healthy first: Compose only waits for it to start, and a migration job
  // that connects while PostgreSQL initialises fails.
  const needed = new Set();
  const visit = name => {
    for (const dependency of Object.keys(compose.services[name]?.depends_on ?? {})) {
      if (!needed.has(dependency)) needed.add(dependency), visit(dependency);
    }
  };
  for (const [name] of targets) visit(name);
  const infrastructure = [...needed].filter(name => {
    const service = compose.services[name];
    return service && !images.has(service.image) && !oneShot(service) && service.healthcheck;
  });
  if (infrastructure.length) inProject('up', '--detach', '--wait', '--wait-timeout', '180', ...infrastructure);
  inProject('up', '--detach', '--no-build', ...targets.map(([name]) => name));
  for (const [name, service] of targets) {
    const port = containerPort(service);
    if (!port) continue;
    // As `localhost`: Rust MCP servers only answer the hosts in MCP_ALLOWED_HOSTS.
    const published = inProject('port', name, String(port)).split('\n')[0];
    const base = `http://localhost:${published.split(':').at(-1)}`;
    let healthy = false;
    for (let attempt = 0; attempt < 240 && !healthy; attempt++) {
      assertUp(name);
      healthy = await fetch(`${base}/health`, {signal: AbortSignal.timeout(1000)}).then(r => r.ok, () => false);
      if (!healthy) await new Promise(resolve => setTimeout(resolve, 500));
    }
    assert.ok(healthy, `${name} did not report healthy`);
    // Rust serves /openapi.json; TypeScript serves /api/<VERSION>/openapi
    // ({latest, v1, ...}).
    const version = service.environment?.VERSION;
    let document;
    for (const route of ['/openapi.json', `/api${version ? `/${version}` : ''}/openapi`]) {
      const response = await fetch(`${base}${route}`, {signal: AbortSignal.timeout(10_000)});
      if (response.ok) { document = await response.json(); break; }
    }
    assert.ok(document?.paths ?? document?.latest?.paths, `${name} must serve its OpenAPI document`);
    let checks = 'health and OpenAPI';
    // Rust processes declare MCP_ENABLED; TypeScript (Zod) servers mount /mcp
    // on their HTTP port.
    const mcpRequired = String(service.environment?.MCP_ENABLED) === 'true';
    const probe = await fetch(`${base}/mcp`, {method: 'POST', signal: AbortSignal.timeout(10_000),
      headers: {'content-type': 'application/json', accept: 'application/json, text/event-stream'},
      body: JSON.stringify({jsonrpc: '2.0', id: 0, method: 'ping'})}).catch(() => undefined);
    if (probe?.status === 401) {
      // Tools that call protected routes: MCP requires the same credential,
      // which CI does not have. The endpoint must still challenge properly.
      assert.match(probe.headers.get('www-authenticate') ?? '', /^Bearer\b/,
        `${name} must challenge MCP clients with WWW-Authenticate: Bearer`);
      checks += ' and MCP (credential required)';
    } else if (mcpRequired || (probe && probe.status !== 404)) {
      mcpSession = undefined;
      const initialized = await rpc(base, 'initialize', {protocolVersion: '2025-11-25', capabilities: {},
        clientInfo: {name: 'forklaunch-ci', version: '1.0.0'}});
      assert.ok(initialized.capabilities?.tools, `${name} must advertise MCP tools`);
      const {tools} = await rpc(base, 'tools/list');
      assert.ok(tools.length > 0, `${name} must list MCP tools`);
      checks += ' and MCP';
    }
    console.log(`PASS ${name}: ${dockerfile} ${checks}`);
  }
  for (const [name] of targets) assertUp(name);
  for (const [name, service] of targets) if (!containerPort(service)) console.log(`PASS ${name}: ${dockerfile} stays up`);
  failed = false;
} finally {
  if (failed) {
    try { console.error(inProject('logs', '--no-color', '--tail', '200')); } catch (error) { console.error(String(error)); }
  }
  try { inProject('down', '--volumes', '--remove-orphans', '--timeout', '15'); } catch (error) { console.error(String(error)); }
  rmSync(directory, {recursive: true, force: true});
}
