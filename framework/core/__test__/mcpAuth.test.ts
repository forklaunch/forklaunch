import { ZodSchemaValidator } from '@forklaunch/validator/zod';
import http from 'http';
import { SignJWT } from 'jose';
import { describe, expect, it, vi } from 'vitest';
import {
  createRouteMcpAuthenticate,
  getGeneratedMcpAuthenticate
} from '../src/http/mcpGenerator/mcpAuth';
import { generateMcpServer } from '../src/http/mcpGenerator/mcpGenerator';
import { createMcpHttpHandler } from '../src/http/mcpGenerator/mcpHttpHandler';

const SECRET = 'mcp-auth-secret';

async function jwt(sub: string, secret = SECRET) {
  return new SignJWT({ sub, organizationId: 'org-1' })
    .setProtectedHeader({ alg: 'HS256' })
    .setExpirationTime('5m')
    .sign(new TextEncoder().encode(secret));
}

function request(headers: Record<string, string>) {
  return { headers } as unknown as http.IncomingMessage;
}

const schemaValidator = new ZodSchemaValidator();

function application(
  routes: {
    name: string;
    access: string;
    auth?: Record<string, unknown>;
  }[]
) {
  return {
    basePath: '/api' as const,
    routes: routes.map((route, index) => ({
      basePath: '/r' as const,
      path: `/${index}`,
      method: 'get' as const,
      contractDetails: {
        name: route.name,
        access: route.access,
        summary: route.name,
        ...(route.auth ? { auth: route.auth } : {}),
        responses: { 200: { ok: schemaValidator.string } }
      }
    })),
    routers: [],
    _fetchMap: {},
    sdk: {},
    sdkPaths: {}
  } as never;
}

describe('createRouteMcpAuthenticate', () => {
  const jwtAuth = { jwt: { signatureKey: SECRET } };

  it('accepts a bearer token the routes would accept and returns its claims', async () => {
    const authenticate = createRouteMcpAuthenticate([jwtAuth]);
    const auth = await authenticate(
      request({ authorization: `Bearer ${await jwt('ada')}` })
    );
    expect(auth).toMatchObject({ sub: 'ada', organizationId: 'org-1' });
  });

  it('rejects missing, malformed, wrongly prefixed and forged credentials', async () => {
    const authenticate = createRouteMcpAuthenticate([jwtAuth]);
    expect(await authenticate(request({}))).toBeUndefined();
    expect(
      await authenticate(request({ authorization: 'Bearer' }))
    ).toBeUndefined();
    expect(
      await authenticate(
        request({ authorization: `Token ${await jwt('ada')}` })
      )
    ).toBeUndefined();
    expect(
      await authenticate(
        request({ authorization: `Bearer ${await jwt('ada', 'other-key')}` })
      )
    ).toBeUndefined();
  });

  it('honours the route auth header name and token prefix', async () => {
    const authenticate = createRouteMcpAuthenticate([
      { ...jwtAuth, headerName: 'x-api-token', tokenPrefix: 'Token' }
    ]);
    const token = await jwt('grace');
    expect(
      await authenticate(request({ authorization: `Bearer ${token}` }))
    ).toBeUndefined();
    expect(
      await authenticate(request({ 'x-api-token': `Token ${token}` }))
    ).toMatchObject({ sub: 'grace' });
  });

  it('accepts a credential that any exposed route would accept', async () => {
    const authenticate = createRouteMcpAuthenticate([
      { jwt: { signatureKey: 'first-key' } },
      jwtAuth
    ]);
    expect(
      await authenticate(
        request({ authorization: `Bearer ${await jwt('linus')}` })
      )
    ).toMatchObject({ sub: 'linus' });
  });

  it('verifies basic credentials with the route login', async () => {
    const login = vi.fn(
      (user: string, password: string) => user === 'ops' && password === 'pw'
    );
    const authenticate = createRouteMcpAuthenticate([{ basic: { login } }]);
    const encode = (value: string) => Buffer.from(value).toString('base64');
    expect(
      await authenticate(
        request({ authorization: `Basic ${encode('ops:pw')}` })
      )
    ).toEqual({ sub: 'ops' });
    expect(
      await authenticate(
        request({ authorization: `Basic ${encode('ops:wrong')}` })
      )
    ).toBeUndefined();
  });

  it('never accepts anything for HMAC-only routes', async () => {
    const authenticate = createRouteMcpAuthenticate([
      { hmac: { secretKeys: { svc: 'k' } } }
    ]);
    expect(
      await authenticate(request({ authorization: 'HMAC keyId=svc' }))
    ).toBeUndefined();
  });
});

describe('generateMcpServer endpoint authentication', () => {
  const generate = (
    routes: Parameters<typeof application>[0],
    authenticate?: Parameters<typeof generateMcpServer>[9],
    logger?: { info: () => void; warn: () => void }
  ) =>
    generateMcpServer(
      schemaValidator,
      'http',
      'localhost',
      3000,
      '1.0.0',
      application(routes),
      undefined,
      undefined,
      undefined,
      authenticate,
      logger
    );

  it('leaves the endpoint open when every exposed route is public', () => {
    const server = generate([
      { name: 'Public', access: 'public' },
      {
        name: 'PublicWithAuth',
        access: 'public',
        auth: { jwt: { signatureKey: SECRET } }
      }
    ]);
    expect(getGeneratedMcpAuthenticate(server)).toBeUndefined();
  });

  it('requires a verified credential when an exposed route needs one, and says so', async () => {
    const logger = { info: vi.fn(), warn: vi.fn() };
    const server = generate(
      [
        { name: 'Public', access: 'public' },
        {
          name: 'Protected',
          access: 'protected',
          auth: { jwt: { signatureKey: SECRET } }
        }
      ],
      undefined,
      logger
    );
    const authenticate = getGeneratedMcpAuthenticate(server);
    expect(authenticate).toBeDefined();
    expect(logger.info).toHaveBeenCalledWith(
      expect.stringContaining('MCP endpoint requires one')
    );
    expect(await authenticate!(request({}))).toBeUndefined();
    expect(
      await authenticate!(
        request({ authorization: `Bearer ${await jwt('ada')}` })
      )
    ).toMatchObject({ sub: 'ada' });
  });

  it('uses an explicit authenticate hook as given', () => {
    const hook = async () => ({ user: 'hook' });
    const server = generate(
      [
        {
          name: 'Protected',
          access: 'protected',
          auth: { jwt: { signatureKey: SECRET } }
        }
      ],
      hook
    );
    expect(getGeneratedMcpAuthenticate(server)).toBe(hook);
  });

  it('fails closed when the only credential routes are HMAC-signed', async () => {
    const server = generate([
      {
        name: 'Signed',
        access: 'internal',
        auth: { hmac: { secretKeys: { svc: 'k' } } }
      }
    ]);
    const authenticate = getGeneratedMcpAuthenticate(server);
    expect(authenticate).toBeDefined();
    expect(
      await authenticate!(request({ authorization: 'HMAC keyId=svc' }))
    ).toBeUndefined();
  });

  it('answers a request without a credential with 401 and a Bearer challenge', async () => {
    const server = generate([
      {
        name: 'Protected',
        access: 'protected',
        auth: { jwt: { signatureKey: SECRET } }
      }
    ]);
    const handler = createMcpHttpHandler(server);
    const response = await handler.handle(
      new Request('http://localhost/mcp', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: '{}'
      }),
      request({})
    );
    expect(response.status).toBe(401);
    expect(response.headers.get('www-authenticate')).toBe('Bearer');
    await handler.close();
  });
});
