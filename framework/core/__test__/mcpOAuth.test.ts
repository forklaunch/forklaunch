import { ZodSchemaValidator } from '@forklaunch/validator/zod';
import http from 'http';
import {
  createLocalJWKSet,
  exportJWK,
  generateKeyPair,
  type JWK,
  SignJWT
} from 'jose';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { generateMcpServer } from '../src/http/mcpGenerator/mcpGenerator';
import { createMcpHttpHandler } from '../src/http/mcpGenerator/mcpHttpHandler';
import {
  canonicalMcpResource,
  createMcpOAuthAuthenticate,
  mcpBearerChallenge,
  McpInsufficientScopeError,
  mcpProtectedResourceMetadata,
  resolveMcpOAuth,
  trimTrailingSlashes
} from '../src/http/mcpGenerator/mcpOAuth';

const ISSUER = 'https://iam.example.com/api/auth';
const RESOURCE = 'https://api.example.com/mcp';
const server = {
  protocol: 'http',
  host: 'localhost',
  port: 3000,
  path: '/mcp'
};

let privateKey: CryptoKey;
let jwk: JWK;

beforeAll(async () => {
  const pair = await generateKeyPair('RS256');
  privateKey = pair.privateKey;
  jwk = { ...(await exportJWK(pair.publicKey)), kid: 'k1', alg: 'RS256' };
});

afterEach(() => {
  delete process.env.MCP_AUTHORIZATION_SERVERS;
  delete process.env.MCP_RESOURCE_URL;
  delete process.env.MCP_REQUIRED_SCOPES;
});

async function token(claims: {
  aud?: string | string[];
  iss?: string;
  scope?: string;
  exp?: string;
}) {
  return new SignJWT({
    sub: 'user-1',
    activeOrganizationId: 'org-1',
    ...(claims.scope ? { scope: claims.scope } : {})
  })
    .setProtectedHeader({ alg: 'RS256', kid: 'k1' })
    .setIssuer(claims.iss ?? ISSUER)
    .setAudience(claims.aud ?? RESOURCE)
    .setExpirationTime(claims.exp ?? '5m')
    .sign(privateKey);
}

const request = (authorization?: string) =>
  ({
    headers: authorization ? { authorization } : {}
  }) as unknown as http.IncomingMessage;

describe('resolveMcpOAuth', () => {
  it('is off without an authorization server', () => {
    expect(resolveMcpOAuth(undefined, server)).toBeUndefined();
    expect(() => resolveMcpOAuth({}, server)).toThrow(/authorization server/);
  });

  it('turns on from the environment and derives the resource', () => {
    process.env.MCP_AUTHORIZATION_SERVERS = `${ISSUER}, https://other.example`;
    const oauth = resolveMcpOAuth(undefined, server)!;
    expect(oauth.authorizationServers).toEqual([
      ISSUER,
      'https://other.example'
    ]);
    expect(oauth.resource).toBe('http://localhost:3000/mcp');
    expect(oauth.issuer).toEqual(oauth.authorizationServers);
  });

  it('canonicalises the resource and inserts the metadata path (RFC 9728)', () => {
    const oauth = resolveMcpOAuth(
      {
        authorizationServers: [ISSUER],
        resource: 'HTTPS://API.Example.com/mcp/#frag'
      },
      server
    )!;
    expect(oauth.resource).toBe(RESOURCE);
    expect(oauth.metadataUrl).toBe(
      'https://api.example.com/.well-known/oauth-protected-resource/mcp'
    );
    expect(oauth.metadataPaths).toEqual([
      '/.well-known/oauth-protected-resource',
      '/.well-known/oauth-protected-resource/mcp'
    ]);
    expect(canonicalMcpResource('https://api.example.com/')).toBe(
      'https://api.example.com'
    );
  });

  it('publishes the protected resource metadata', () => {
    const oauth = resolveMcpOAuth(
      {
        authorizationServers: [ISSUER],
        resource: RESOURCE,
        scopesSupported: ['mcp:tools'],
        resourceName: 'Notes'
      },
      server
    )!;
    expect(mcpProtectedResourceMetadata(oauth)).toEqual({
      resource: RESOURCE,
      authorization_servers: [ISSUER],
      bearer_methods_supported: ['header'],
      scopes_supported: ['mcp:tools'],
      resource_name: 'Notes'
    });
  });
});

describe('mcpBearerChallenge', () => {
  it('names the metadata and scopes, and the error when a token was sent', () => {
    expect(mcpBearerChallenge(undefined)).toBe('Bearer');
    const oauth = resolveMcpOAuth(
      {
        authorizationServers: [ISSUER],
        resource: RESOURCE,
        requiredScopes: ['mcp:tools']
      },
      server
    )!;
    expect(mcpBearerChallenge(oauth)).toBe(
      'Bearer scope="mcp:tools", resource_metadata="https://api.example.com/.well-known/oauth-protected-resource/mcp"'
    );
    expect(mcpBearerChallenge(oauth, { code: 'invalid_token' })).toMatch(
      /^Bearer error="invalid_token", scope="mcp:tools", resource_metadata=/
    );
  });
});

describe('createMcpOAuthAuthenticate', () => {
  const oauth = () =>
    resolveMcpOAuth(
      { authorizationServers: [ISSUER], resource: RESOURCE },
      server
    )!;
  const authenticate = () =>
    createMcpOAuthAuthenticate(oauth(), createLocalJWKSet({ keys: [jwk] }));

  it('accepts a token issued for this server and returns its claims', async () => {
    const claims = await authenticate()(request(`Bearer ${await token({})}`));
    expect(claims).toMatchObject({
      sub: 'user-1',
      activeOrganizationId: 'org-1',
      aud: RESOURCE
    });
    // Audience lists that include this server are fine too.
    expect(
      await authenticate()(
        request(
          `Bearer ${await token({ aud: ['https://other.example', RESOURCE] })}`
        )
      )
    ).toMatchObject({ sub: 'user-1' });
  });

  it('refuses tokens for another audience or issuer, expired ones and no token', async () => {
    const check = authenticate();
    await expect(
      check(
        request(`Bearer ${await token({ aud: 'https://api.example.com' })}`)
      )
    ).rejects.toThrow();
    await expect(
      check(request(`Bearer ${await token({ iss: 'https://evil.example' })}`))
    ).rejects.toThrow();
    await expect(
      check(request(`Bearer ${await token({ exp: '-1m' })}`))
    ).rejects.toThrow();
    expect(await check(request())).toBeUndefined();
    expect(await check(request('Basic dXNlcjpwYXNz'))).toBeUndefined();
  });

  it('reports missing required scopes', async () => {
    const check = createMcpOAuthAuthenticate(
      resolveMcpOAuth(
        {
          authorizationServers: [ISSUER],
          resource: RESOURCE,
          requiredScopes: ['mcp:tools']
        },
        server
      )!,
      createLocalJWKSet({ keys: [jwk] })
    );
    await expect(
      check(request(`Bearer ${await token({ scope: 'openid' })}`))
    ).rejects.toBeInstanceOf(McpInsufficientScopeError);
    expect(
      await check(
        request(`Bearer ${await token({ scope: 'openid mcp:tools' })}`)
      )
    ).toMatchObject({ sub: 'user-1' });
  });
});

describe('MCP handler with OAuth', () => {
  it('challenges with resource_metadata and serves the metadata', async () => {
    const validator = new ZodSchemaValidator();
    const mcpServer = generateMcpServer(
      validator,
      'http',
      'localhost',
      3000,
      '1.0.0',
      {
        basePath: '/api' as const,
        routes: [],
        routers: [],
        _fetchMap: {},
        sdk: {},
        sdkPaths: {}
      } as never,
      {
        oauth: {
          authorizationServers: [ISSUER],
          resource: RESOURCE,
          jwksUrl: 'http://127.0.0.1:9/jwks'
        }
      }
    );
    const handler = createMcpHttpHandler(mcpServer);
    expect(handler.metadataPaths).toContain(
      '/.well-known/oauth-protected-resource/mcp'
    );
    const metadata = await handler.protectedResourceMetadata().json();
    expect(metadata).toMatchObject({
      resource: RESOURCE,
      authorization_servers: [ISSUER]
    });

    const post = (authorization?: string) =>
      handler.handle(
        new Request('http://localhost/mcp', {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            ...(authorization ? { authorization } : {})
          },
          body: '{}'
        }),
        request(authorization)
      );
    const anonymous = await post();
    expect(anonymous.status).toBe(401);
    expect(anonymous.headers.get('www-authenticate')).toBe(
      'Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource/mcp"'
    );
    const invalid = await post('Bearer not-a-jwt');
    expect(invalid.status).toBe(401);
    expect(invalid.headers.get('www-authenticate')).toMatch(
      /^Bearer error="invalid_token", resource_metadata=/
    );
    await handler.close();
  });
});

describe('trimTrailingSlashes', () => {
  it('trims trailing slashes in linear time', () => {
    expect(trimTrailingSlashes('/mcp///')).toBe('/mcp');
    expect(trimTrailingSlashes('/')).toBe('');
    expect(trimTrailingSlashes('/a/b')).toBe('/a/b');
    const hostile = '/' + '/'.repeat(200_000) + 'x' + '/'.repeat(200_000);
    const started = performance.now();
    expect(trimTrailingSlashes(hostile)).toBe(hostile.slice(0, 200_002));
    expect(performance.now() - started).toBeLessThan(250);
  });
});

describe('OAuth startup logging', () => {
  it('never logs OAuth settings such as the JWKS URL', () => {
    const lines: string[] = [];
    const logger = {
      info: (message: string) => lines.push(message),
      warn: (message: string) => lines.push(message)
    };
    generateMcpServer(
      new ZodSchemaValidator(),
      'http',
      'localhost',
      3000,
      '1.0.0',
      {
        basePath: '/api' as const,
        routes: [],
        routers: [],
        _fetchMap: {},
        sdk: {},
        sdkPaths: {}
      } as never,
      {
        oauth: {
          authorizationServers: [ISSUER],
          resource: RESOURCE,
          jwksUrl: 'https://iam.example.com/private-jwks?key=secret'
        }
      },
      undefined,
      undefined,
      undefined,
      logger
    );
    expect(lines.some((line) => line.includes('OAuth on'))).toBe(true);
    for (const line of lines) {
      expect(line).not.toContain('private-jwks');
      expect(line).not.toContain('secret');
    }
  });
});
