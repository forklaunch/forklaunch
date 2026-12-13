import {
  createMcpHttpHandler,
  ExpressLikeApplicationOptions,
  OpenTelemetryCollector,
  SessionObject
} from '@forklaunch/core/http';
import { SchemaValidator, string } from '@forklaunch/validator/zod';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import { FastMCP } from 'fastmcp';
import { createHmac, generateKeyPairSync, sign } from 'crypto';
import http from 'http';
import { forklaunchExpress, forklaunchRouter } from '../index';

const zodSchemaValidator = SchemaValidator();
const openTelemetryCollector = new OpenTelemetryCollector('test');

const BASE_PORT = 6491;

type McpOptions = Exclude<
  ExpressLikeApplicationOptions<
    ReturnType<typeof SchemaValidator>,
    SessionObject<ReturnType<typeof SchemaValidator>>
  >['mcp'],
  false | undefined
>;

function buildApp(mcp?: McpOptions) {
  const app = forklaunchExpress(zodSchemaValidator, openTelemetryCollector, {
    mcp
  });
  const router = forklaunchRouter(
    '/greetings',
    zodSchemaValidator,
    openTelemetryCollector
  );
  router.get(
    '/:name',
    {
      name: 'GetGreeting',
      access: 'public',
      summary: 'Greets a name',
      params: { name: string },
      responses: { 200: { json: { greeting: string } } }
    },
    (req, res) => {
      res.status(200).json({ greeting: `hello ${req.params.name}` });
    }
  );
  router.get(
    '/echo/headers',
    {
      name: 'EchoHeaders',
      access: 'public',
      summary: 'Echoes the forwarded caller headers',
      responses: {
        200: { json: { authorization: string, correlationId: string } }
      }
    },
    (req, res) => {
      res.status(200).json({
        authorization: String(req.headers.authorization ?? ''),
        correlationId: String(req.headers['x-correlation-id'] ?? '')
      });
    }
  );
  app.use(router);
  return app;
}

async function start(
  app: ReturnType<typeof buildApp>,
  port: number
): Promise<() => Promise<void>> {
  const server = app.listen(port, '127.0.0.1');
  await new Promise<void>((resolve) => server.once('listening', resolve));
  return () =>
    new Promise<void>((resolve) => {
      server.closeAllConnections();
      server.close(() => resolve());
    });
}

/** Sends each request to the next upstream in turn, like a load balancer
 * without sticky sessions in front of several tasks. */
async function startRoundRobinProxy(
  port: number,
  upstreamPorts: number[]
): Promise<() => Promise<void>> {
  let next = 0;
  const server = http.createServer((req, res) => {
    const target = upstreamPorts[next++ % upstreamPorts.length];
    const upstream = http.request(
      {
        host: '127.0.0.1',
        port: target,
        path: req.url,
        method: req.method,
        headers: req.headers
      },
      (upstreamResponse) => {
        res.writeHead(
          upstreamResponse.statusCode ?? 502,
          upstreamResponse.headers
        );
        upstreamResponse.pipe(res);
      }
    );
    upstream.on('error', () => {
      res.writeHead(502);
      res.end();
    });
    req.pipe(upstream);
  });
  server.listen(port, '127.0.0.1');
  await new Promise<void>((resolve) => server.once('listening', resolve));
  return () =>
    new Promise<void>((resolve) => {
      server.closeAllConnections();
      server.close(() => resolve());
    });
}

async function connect(port: number, headers?: Record<string, string>) {
  const client = new Client({ name: 'test-client', version: '1.0.0' });
  const transport = new StreamableHTTPClientTransport(
    new URL(`http://127.0.0.1:${port}/mcp`),
    headers ? { requestInit: { headers } } : undefined
  );
  await client.connect(transport);
  return { client, transport };
}

const initializeBody = JSON.stringify({
  jsonrpc: '2.0',
  id: 1,
  method: 'initialize',
  params: {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'raw', version: '1' }
  }
});
const mcpHeaders = {
  'Content-Type': 'application/json',
  Accept: 'application/json, text/event-stream'
};

describe('MCP served on the application port', () => {
  const PORT = BASE_PORT;
  let stop: () => Promise<void>;

  beforeAll(async () => {
    stop = await start(buildApp(), PORT);
  });

  afterAll(async () => {
    await stop();
  });

  it('serves the API, health and MCP on the same port', async () => {
    const api = await fetch(`http://127.0.0.1:${PORT}/greetings/ada`);
    expect(api.status).toBe(200);
    expect(await api.json()).toEqual({ greeting: 'hello ada' });

    const health = await fetch(`http://127.0.0.1:${PORT}/health`);
    expect(health.status).toBe(200);

    const { client } = await connect(PORT);
    const { tools } = await client.listTools();
    expect(tools.map((tool) => tool.name)).toContain('GetGreeting');

    const result = await client.callTool({
      name: 'GetGreeting',
      arguments: { params: { name: 'grace' } }
    });
    expect(result.isError).toBeFalsy();
    expect(JSON.stringify(result.content)).toContain('hello grace');
    await client.close();
  });

  it('does not open a second listener on PORT + 2000', async () => {
    await expect(
      fetch(`http://127.0.0.1:${PORT + 2000}/mcp`, {
        method: 'POST',
        headers: mcpHeaders,
        body: initializeBody
      })
    ).rejects.toThrow();
  });

  it('is stateless by default: no session id, any request stands alone', async () => {
    const initialize = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: mcpHeaders,
      body: initializeBody
    });
    expect(initialize.status).toBe(200);
    expect(initialize.headers.get('mcp-session-id')).toBeNull();
    await initialize.text();

    const list = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: { ...mcpHeaders, 'mcp-protocol-version': '2025-06-18' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' })
    });
    expect(list.status).toBe(200);
    expect(await list.text()).toContain('GetGreeting');

    const stream = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'GET',
      headers: { Accept: 'text/event-stream' }
    });
    expect(stream.status).toBe(405);
  });

  it('forwards the caller credentials and correlation id to routes', async () => {
    const { client } = await connect(PORT, {
      Authorization: 'Bearer caller-token',
      'x-correlation-id': 'corr-123'
    });
    const result = await client.callTool({
      name: 'EchoHeaders',
      arguments: {}
    });
    expect(result.isError).toBeFalsy();
    expect(JSON.parse((result.content as { text: string }[])[0].text)).toEqual({
      authorization: 'Bearer caller-token',
      correlationId: 'corr-123'
    });
    await client.close();
  });
});

describe('MCP behind a load balancer without sticky sessions', () => {
  const [A, B, PROXY, STATEFUL_A, STATEFUL_B, STATEFUL_PROXY] = [
    2, 4, 6, 8, 10, 12
  ].map((offset) => BASE_PORT + offset);
  const stops: (() => Promise<void>)[] = [];

  beforeAll(async () => {
    stops.push(
      await start(buildApp(), A),
      await start(buildApp(), B),
      await startRoundRobinProxy(PROXY, [A, B]),
      await start(buildApp({ sessions: 'stateful' }), STATEFUL_A),
      await start(buildApp({ sessions: 'stateful' }), STATEFUL_B),
      await startRoundRobinProxy(STATEFUL_PROXY, [STATEFUL_A, STATEFUL_B])
    );
  });

  afterAll(async () => {
    await Promise.all(stops.map((stop) => stop()));
  });

  it('works across instances in the default stateless mode', async () => {
    const { client } = await connect(PROXY);
    for (const name of ['ada', 'grace', 'linus', 'barbara']) {
      const result = await client.callTool({
        name: 'GetGreeting',
        arguments: { params: { name } }
      });
      expect(JSON.stringify(result.content)).toContain(`hello ${name}`);
    }
    await client.close();
  });

  it('breaks across instances in stateful mode', async () => {
    await expect(
      (async () => {
        const { client } = await connect(STATEFUL_PROXY);
        await client.listTools();
        await client.listTools();
      })()
    ).rejects.toThrow();
  });
});

describe('MCP stateful sessions', () => {
  const PORT = BASE_PORT + 14;
  let stop: () => Promise<void>;

  beforeAll(async () => {
    stop = await start(
      buildApp({ sessions: 'stateful', sessionIdleTimeoutMs: 300 }),
      PORT
    );
  });

  afterAll(async () => {
    await stop();
  });

  it('keeps sessions separate and rejects unknown session ids', async () => {
    const a = await connect(PORT);
    const b = await connect(PORT);
    expect(a.transport.sessionId).toBeDefined();
    expect(a.transport.sessionId).not.toBe(b.transport.sessionId);

    const unknown = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: { ...mcpHeaders, 'mcp-session-id': 'not-a-session' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' })
    });
    expect(unknown.status).toBe(404);

    await a.transport.terminateSession();
    const afterDelete = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: {
        ...mcpHeaders,
        'mcp-session-id': a.transport.sessionId ?? 'missing',
        'mcp-protocol-version': '2025-06-18'
      },
      body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/list' })
    });
    expect(afterDelete.status).toBe(404);

    const stillWorks = await b.client.listTools();
    expect(stillWorks.tools.length).toBeGreaterThan(0);
    await a.client.close();
    await b.client.close();
  });

  it('rejects requests other than initialize without a session', async () => {
    const response = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: mcpHeaders,
      body: JSON.stringify({ jsonrpc: '2.0', id: 4, method: 'tools/list' })
    });
    expect(response.status).toBe(400);
  });

  it('closes sessions that sit idle past the timeout', async () => {
    const { client, transport } = await connect(PORT);
    expect((await client.listTools()).tools.length).toBeGreaterThan(0);

    await new Promise((resolve) => setTimeout(resolve, 1000));

    const expired = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: {
        ...mcpHeaders,
        'mcp-session-id': transport.sessionId ?? 'missing',
        'mcp-protocol-version': '2025-06-18'
      },
      body: JSON.stringify({ jsonrpc: '2.0', id: 5, method: 'tools/list' })
    });
    expect(expired.status).toBe(404);
    await client.close().catch(() => undefined);
  });

  it('refuses stateful sessions with more than one worker', () => {
    expect(() =>
      createMcpHttpHandler(new FastMCP({ name: 'x', version: '1.0.0' }), {
        sessions: 'stateful',
        workerCount: 2
      })
    ).toThrow(/cannot be shared across workers/);
  });
});

describe('MCP on the application port with authenticate', () => {
  const PORT = BASE_PORT + 16;
  let stop: () => Promise<void>;

  beforeAll(async () => {
    stop = await start(
      buildApp({
        authenticate: async (request) =>
          request.headers.authorization === 'Bearer good-token'
            ? { user: 'ada' }
            : undefined
      }),
      PORT
    );
  });

  afterAll(async () => {
    await stop();
  });

  it('returns 401 without a valid token', async () => {
    const response = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: mcpHeaders,
      body: initializeBody
    });
    expect(response.status).toBe(401);
    expect(response.headers.get('www-authenticate')).toBe('Bearer');

    await expect(
      connect(PORT, { Authorization: 'Bearer bad-token' })
    ).rejects.toThrow();
  });

  it('serves tools with a valid token and passes it to routes', async () => {
    const { client } = await connect(PORT, {
      Authorization: 'Bearer good-token'
    });
    const { tools } = await client.listTools();
    expect(tools.map((tool) => tool.name)).toContain('GetGreeting');

    const result = await client.callTool({
      name: 'EchoHeaders',
      arguments: {}
    });
    expect(
      JSON.parse((result.content as { text: string }[])[0].text).authorization
    ).toBe('Bearer good-token');
    await client.close();
  });
});

const JWT_SECRET = 'mcp-test-secret';

/** An HS256 token for `sub`, signed with the routes' key unless given one. */
function signJwt(sub: string, secret = JWT_SECRET): string {
  const encode = (value: object) =>
    Buffer.from(JSON.stringify(value)).toString('base64url');
  const unsigned = `${encode({ alg: 'HS256', typ: 'JWT' })}.${encode({
    sub,
    exp: Math.floor(Date.now() / 1000) + 300
  })}`;
  const signature = createHmac('sha256', secret)
    .update(unsigned)
    .digest('base64url');
  return `${unsigned}.${signature}`;
}

/** An app whose MCP tools call a JWT-protected route. */
function buildAuthedApp(mcp?: McpOptions) {
  const app = buildApp(mcp);
  const router = forklaunchRouter(
    '/secure',
    zodSchemaValidator,
    openTelemetryCollector
  );
  router.get(
    '/whoami',
    {
      name: 'WhoAmI',
      access: 'protected',
      summary: 'Returns the caller and the headers the route received',
      requestHeaders: {
        authorization: string,
        'x-tenant': string
      },
      auth: {
        jwt: { signatureKey: JWT_SECRET },
        allowedRoles: new Set(['member']),
        surfaceRoles: () => new Set(['member'])
      },
      responses: {
        200: {
          json: { sub: string, authorization: string, tenant: string }
        }
      }
    },
    (req, res) => {
      res.status(200).json({
        sub: String(req.session?.sub ?? ''),
        authorization: String(req.headers.authorization ?? ''),
        tenant: String(req.headers['x-tenant'] ?? '')
      });
    }
  );
  router.get(
    '/custom-header',
    {
      name: 'CustomHeaderRoute',
      access: 'protected',
      summary: 'A route whose credential travels in x-api-token',
      requestHeaders: {
        'x-api-token': string,
        'x-trace-note': string
      },
      auth: {
        headerName: 'x-api-token',
        jwt: { signatureKey: JWT_SECRET },
        allowedRoles: new Set(['member']),
        surfaceRoles: () => new Set(['member'])
      },
      responses: { 200: { json: { token: string } } }
    },
    (req, res) => {
      res.status(200).json({ token: String(req.headers['x-api-token'] ?? '') });
    }
  );
  app.use(router);
  return app;
}

describe('MCP in front of authenticated routes', () => {
  const PORT = BASE_PORT + 18;
  let stop: () => Promise<void>;

  beforeAll(async () => {
    stop = await start(buildAuthedApp(), PORT);
  });

  afterAll(async () => {
    await stop();
  });

  it('requires a credential by default: 401 with a Bearer challenge', async () => {
    const response = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: mcpHeaders,
      body: initializeBody
    });
    expect(response.status).toBe(401);
    expect(response.headers.get('www-authenticate')).toBe('Bearer');

    const forged = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: {
        ...mcpHeaders,
        Authorization: `Bearer ${signJwt('mallory', 'not-the-key')}`
      },
      body: initializeBody
    });
    expect(forged.status).toBe(401);
    expect(forged.headers.get('www-authenticate')).toBe('Bearer');
  });

  it('never asks the model for a credential header', async () => {
    const { client } = await connect(PORT, {
      Authorization: `Bearer ${signJwt('ada')}`
    });
    const { tools } = await client.listTools();
    const schemaOf = (name: string) =>
      JSON.stringify(tools.find((tool) => tool.name === name)?.inputSchema);

    const whoAmI = schemaOf('WhoAmI');
    expect(whoAmI).toContain('x-tenant');
    expect(whoAmI.toLowerCase()).not.toContain('authorization');

    const custom = schemaOf('CustomHeaderRoute');
    expect(custom).toContain('x-trace-note');
    expect(custom.toLowerCase()).not.toContain('x-api-token');
    expect(custom.toLowerCase()).not.toContain('authorization');
    await client.close();
  });

  it('calls routes with the MCP request credential, never a tool argument', async () => {
    // Re-signing after the call can change the expiry at a second boundary.
    const token = `Bearer ${signJwt('ada')}`;
    const { client } = await connect(PORT, { Authorization: token });
    const result = await client.callTool({
      name: 'WhoAmI',
      arguments: {
        headers: {
          'x-tenant': 'acme',
          authorization: `Bearer ${signJwt('mallory')}`,
          Authorization: `Bearer ${signJwt('mallory')}`
        }
      }
    });
    expect(result.isError).toBeFalsy();
    const body = JSON.parse((result.content as { text: string }[])[0].text);
    expect(body.sub).toBe('ada');
    expect(body.tenant).toBe('acme');
    expect(body.authorization).toBe(token);
    await client.close();
  });

  it('accepts the custom auth header the routes use', async () => {
    const token = `Bearer ${signJwt('grace')}`;
    const { client } = await connect(PORT, { 'x-api-token': token });
    const result = await client.callTool({
      name: 'CustomHeaderRoute',
      arguments: {
        headers: { 'x-trace-note': 'n', 'x-api-token': 'Bearer forged' }
      }
    });
    expect(result.isError).toBeFalsy();
    expect(
      JSON.parse((result.content as { text: string }[])[0].text).token
    ).toBe(token);
    await client.close();
  });
});

describe('MCP with an explicit authenticate hook in front of authenticated routes', () => {
  const PORT = BASE_PORT + 20;
  let stop: () => Promise<void>;

  beforeAll(async () => {
    stop = await start(
      buildAuthedApp({
        authenticate: async (request) =>
          request.headers['x-mcp-key'] === 'let-me-in'
            ? { user: 'hook' }
            : undefined
      }),
      PORT
    );
  });

  afterAll(async () => {
    await stop();
  });

  it('uses the hook instead of the default check', async () => {
    const denied = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: {
        ...mcpHeaders,
        Authorization: `Bearer ${signJwt('ada')}`
      },
      body: initializeBody
    });
    expect(denied.status).toBe(401);
    expect(denied.headers.get('www-authenticate')).toBe('Bearer');

    const { client } = await connect(PORT, { 'x-mcp-key': 'let-me-in' });
    expect((await client.listTools()).tools.length).toBeGreaterThan(0);
    await client.close();
  });
});

describe('MCP authorization (OAuth protected resource)', () => {
  const PORT = BASE_PORT + 22;
  const JWKS_PORT = BASE_PORT + 23;
  const ISSUER = 'https://iam.example.test/api/auth';
  const RESOURCE = `http://127.0.0.1:${PORT}/mcp`;
  const { publicKey, privateKey } = generateKeyPairSync('rsa', {
    modulusLength: 2048
  });
  const signRs256 = (claims: Record<string, unknown>) => {
    const encode = (value: object) =>
      Buffer.from(JSON.stringify(value)).toString('base64url');
    const unsigned = `${encode({ alg: 'RS256', typ: 'JWT', kid: 'k1' })}.${encode(
      {
        iss: ISSUER,
        sub: 'ada',
        exp: Math.floor(Date.now() / 1000) + 300,
        ...claims
      }
    )}`;
    return `${unsigned}.${sign('sha256', Buffer.from(unsigned), privateKey).toString('base64url')}`;
  };
  const stops: (() => Promise<void>)[] = [];

  beforeAll(async () => {
    const jwks = http.createServer((_req, res) => {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          keys: [
            { ...publicKey.export({ format: 'jwk' }), kid: 'k1', alg: 'RS256' }
          ]
        })
      );
    });
    jwks.listen(JWKS_PORT, '127.0.0.1');
    await new Promise<void>((resolve) => jwks.once('listening', resolve));
    stops.push(
      () =>
        new Promise<void>((resolve) => {
          jwks.closeAllConnections();
          jwks.close(() => resolve());
        })
    );
    stops.push(
      await start(
        buildApp({
          oauth: {
            authorizationServers: [ISSUER],
            resource: RESOURCE,
            jwksUrl: `http://127.0.0.1:${JWKS_PORT}/jwks`,
            scopesSupported: ['mcp:tools']
          }
        }),
        PORT
      )
    );
  });

  afterAll(async () => {
    await Promise.all(stops.map((stop) => stop()));
  });

  it('serves Protected Resource Metadata at the root and path-inserted URLs', async () => {
    for (const path of [
      '/.well-known/oauth-protected-resource',
      '/.well-known/oauth-protected-resource/mcp'
    ]) {
      const response = await fetch(`http://127.0.0.1:${PORT}${path}`);
      expect(response.status).toBe(200);
      expect(await response.json()).toEqual({
        resource: RESOURCE,
        authorization_servers: [ISSUER],
        bearer_methods_supported: ['header'],
        scopes_supported: ['mcp:tools']
      });
    }
  });

  it('challenges with resource_metadata and refuses tokens for another audience', async () => {
    const metadata = `http://127.0.0.1:${PORT}/.well-known/oauth-protected-resource/mcp`;
    const anonymous = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: mcpHeaders,
      body: initializeBody
    });
    expect(anonymous.status).toBe(401);
    expect(anonymous.headers.get('www-authenticate')).toBe(
      `Bearer scope="mcp:tools", resource_metadata="${metadata}"`
    );

    const otherAudience = await fetch(`http://127.0.0.1:${PORT}/mcp`, {
      method: 'POST',
      headers: {
        ...mcpHeaders,
        Authorization: `Bearer ${signRs256({ aud: 'https://another.example.test' })}`
      },
      body: initializeBody
    });
    expect(otherAudience.status).toBe(401);
    expect(otherAudience.headers.get('www-authenticate')).toContain(
      'error="invalid_token"'
    );
  });

  it('serves tools for a token issued for this server and forwards it to routes', async () => {
    const token = `Bearer ${signRs256({ aud: RESOURCE })}`;
    const { client } = await connect(PORT, { Authorization: token });
    const result = await client.callTool({
      name: 'EchoHeaders',
      arguments: {}
    });
    expect(
      JSON.parse((result.content as { text: string }[])[0].text).authorization
    ).toBe(token);
    await client.close();
  });
});
