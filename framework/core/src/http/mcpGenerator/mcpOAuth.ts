import http from 'http';
import {
  createRemoteJWKSet,
  JWTPayload,
  jwtVerify,
  type JWTVerifyGetKey
} from 'jose';
import { McpAuthenticate } from './mcpAuth';

/**
 * OAuth for the MCP endpoint, following the MCP authorization spec
 * (revision 2026-07-28): the MCP server is an OAuth 2.1 resource server that
 * publishes Protected Resource Metadata (RFC 9728), answers 401 with a
 * `resource_metadata` challenge, and accepts only access tokens issued for it
 * (RFC 8707 audience binding).
 *
 * Every field falls back to an environment variable, so a platform can turn
 * this on without code changes: `MCP_RESOURCE_URL`,
 * `MCP_AUTHORIZATION_SERVERS` (comma separated), `MCP_JWKS_URL`,
 * `MCP_SCOPES_SUPPORTED` and `MCP_REQUIRED_SCOPES` (space or comma separated).
 */
export type McpOAuthOptions = {
  /**
   * Canonical URI of this MCP server, the RFC 8707 `resource` clients request
   * tokens for, e.g. `https://api.example.com/mcp`. Defaults to
   * `MCP_RESOURCE_URL`, else the URL the server listens on plus the MCP path.
   */
  resource?: string;
  /** Issuer URLs of the authorization servers that issue tokens for it. */
  authorizationServers?: string[];
  /**
   * JWKS that signs access tokens. Defaults to `MCP_JWKS_URL`, else the
   * `jwks_uri` in the first authorization server's metadata.
   */
  jwksUrl?: string;
  /** Accepted `iss` values. Defaults to the authorization servers. */
  issuer?: string | string[];
  /** Algorithms access tokens may use. Defaults to jose's asymmetric set. */
  algorithms?: string[];
  /** Scopes advertised in the metadata (`scopes_supported`). */
  scopesSupported?: string[];
  /**
   * Scopes every token needs. Named in the 401 challenge; a valid token
   * without them gets 403 `insufficient_scope`.
   */
  requiredScopes?: string[];
  /** Human-readable name in the metadata (`resource_name`). */
  resourceName?: string;
};

export type ResolvedMcpOAuth = {
  resource: string;
  authorizationServers: string[];
  jwksUrl?: string;
  issuer: string[];
  algorithms?: string[];
  scopesSupported?: string[];
  requiredScopes?: string[];
  resourceName?: string;
  /** RFC 9728 metadata URL for `resource` (path inserted after the host). */
  metadataUrl: string;
  /** Paths this server answers the metadata on. */
  metadataPaths: string[];
};

const WELL_KNOWN = '/.well-known/oauth-protected-resource';

/** Drops trailing `/` characters in linear time (no backtracking regex). */
export function trimTrailingSlashes(path: string): string {
  let end = path.length;
  while (end > 0 && path.charCodeAt(end - 1) === 47) {
    end--;
  }
  return path.slice(0, end);
}

const list = (value: string | undefined) =>
  value
    ?.split(/[\s,]+/)
    .map((item) => item.trim())
    .filter(Boolean);

/**
 * The canonical form of a resource URI: lowercase scheme and host, no
 * fragment or query, no trailing slash (unless it is the whole path).
 */
export function canonicalMcpResource(resource: string): string {
  const url = new URL(resource);
  if (url.protocol !== 'https:' && url.protocol !== 'http:') {
    throw new Error(`MCP resource must be an http(s) URL: ${resource}`);
  }
  // URL lowercases the scheme and host; drop fragment, query and the
  // trailing slash.
  return `${url.origin}${trimTrailingSlashes(url.pathname)}`;
}

/**
 * Resolves the OAuth settings from options and environment. Returns
 * `undefined` when no authorization server is configured: OAuth is off.
 */
export function resolveMcpOAuth(
  options: McpOAuthOptions | undefined,
  server: { protocol: string; host: string; port: number; path: string }
): ResolvedMcpOAuth | undefined {
  const authorizationServers =
    options?.authorizationServers ??
    list(process.env.MCP_AUTHORIZATION_SERVERS);
  if (!authorizationServers || authorizationServers.length === 0) {
    if (options) {
      throw new Error(
        'mcp.oauth needs at least one authorization server (mcp.oauth.authorizationServers or MCP_AUTHORIZATION_SERVERS).'
      );
    }
    return undefined;
  }
  const resource = canonicalMcpResource(
    options?.resource ??
      process.env.MCP_RESOURCE_URL ??
      `${server.protocol}://${server.host}:${server.port}${server.path}`
  );
  const resourcePath = trimTrailingSlashes(new URL(resource).pathname);
  const metadataUrl = `${new URL(resource).origin}${WELL_KNOWN}${resourcePath}`;
  const issuer = options?.issuer ?? authorizationServers;
  return {
    resource,
    authorizationServers,
    jwksUrl: options?.jwksUrl ?? process.env.MCP_JWKS_URL,
    issuer: Array.isArray(issuer) ? [...issuer] : [issuer as string],
    algorithms: options?.algorithms,
    scopesSupported:
      options?.scopesSupported ?? list(process.env.MCP_SCOPES_SUPPORTED),
    requiredScopes:
      options?.requiredScopes ?? list(process.env.MCP_REQUIRED_SCOPES),
    resourceName: options?.resourceName,
    metadataUrl,
    metadataPaths: [
      ...new Set([
        WELL_KNOWN,
        `${WELL_KNOWN}${resourcePath}`,
        `${WELL_KNOWN}${trimTrailingSlashes(server.path)}`
      ])
    ]
  };
}

/** The RFC 9728 Protected Resource Metadata document. */
export function mcpProtectedResourceMetadata(oauth: ResolvedMcpOAuth) {
  return {
    resource: oauth.resource,
    authorization_servers: oauth.authorizationServers,
    bearer_methods_supported: ['header'],
    ...(oauth.scopesSupported?.length
      ? { scopes_supported: oauth.scopesSupported }
      : {}),
    ...(oauth.resourceName ? { resource_name: oauth.resourceName } : {})
  };
}

/** A JSON response carrying the Protected Resource Metadata. */
export function mcpProtectedResourceMetadataResponse(
  oauth: ResolvedMcpOAuth
): Response {
  return new Response(JSON.stringify(mcpProtectedResourceMetadata(oauth)), {
    status: 200,
    headers: {
      'Content-Type': 'application/json',
      'Cache-Control': 'public, max-age=3600'
    }
  });
}

const quoted = (value: string) => `"${value.replace(/["\\]/g, '\\$&')}"`;

/**
 * The `WWW-Authenticate` value for a refused request: always `Bearer`, with
 * `resource_metadata` and `scope` when OAuth is on, and the RFC 6750 error
 * code when a token was presented.
 */
export function mcpBearerChallenge(
  oauth: ResolvedMcpOAuth | undefined,
  error?: { code: 'invalid_token' | 'insufficient_scope'; description?: string }
): string {
  const parts: string[] = [];
  if (error) {
    parts.push(`error=${quoted(error.code)}`);
  }
  if (oauth) {
    const scope = oauth.requiredScopes?.length
      ? oauth.requiredScopes
      : oauth.scopesSupported;
    if (scope?.length) {
      parts.push(`scope=${quoted(scope.join(' '))}`);
    }
    parts.push(`resource_metadata=${quoted(oauth.metadataUrl)}`);
  }
  if (error?.description) {
    parts.push(`error_description=${quoted(error.description)}`);
  }
  return parts.length ? `Bearer ${parts.join(', ')}` : 'Bearer';
}

/** Thrown by an authenticate hook for a valid token that lacks scopes. */
export class McpInsufficientScopeError extends Error {
  constructor(readonly missing: string[]) {
    super(`Missing scope: ${missing.join(' ')}`);
    this.name = 'McpInsufficientScopeError';
  }
}

function tokenScopes(payload: JWTPayload): Set<string> {
  const scopes = new Set<string>();
  if (typeof payload.scope === 'string') {
    payload.scope.split(' ').forEach((scope) => scope && scopes.add(scope));
  }
  if (Array.isArray(payload.scp)) {
    payload.scp.forEach(
      (scope) => typeof scope === 'string' && scopes.add(scope)
    );
  }
  return scopes;
}

/** RFC 8414 (path inserted), then OpenID Connect discovery, for `issuer`. */
async function discoverJwksUri(issuer: string): Promise<string> {
  const url = new URL(issuer);
  const path = trimTrailingSlashes(url.pathname);
  const candidates = [
    `${url.origin}/.well-known/oauth-authorization-server${path}`,
    `${url.origin}/.well-known/openid-configuration${path}`,
    `${url.origin}${path}/.well-known/openid-configuration`
  ];
  for (const candidate of candidates) {
    try {
      const response = await fetch(candidate, {
        headers: { accept: 'application/json' },
        signal: AbortSignal.timeout(5000)
      });
      if (!response.ok) continue;
      const metadata = (await response.json()) as {
        issuer?: string;
        jwks_uri?: string;
      };
      if (metadata.issuer === issuer && metadata.jwks_uri) {
        return metadata.jwks_uri;
      }
    } catch {
      // try the next discovery location
    }
  }
  throw new Error(`No jwks_uri found in the metadata of ${issuer}`);
}

/**
 * The endpoint's check when OAuth is on: the bearer token must be a JWT
 * signed by the authorization server, from an accepted issuer, unexpired, and
 * issued for this server (`aud` contains `resource`); tokens for any other
 * audience are refused. Returns the token's claims (user and organization),
 * which routes see again when they verify the forwarded token.
 */
export function createMcpOAuthAuthenticate(
  oauth: ResolvedMcpOAuth,
  getKey?: JWTVerifyGetKey
): McpAuthenticate {
  let keys: Promise<JWTVerifyGetKey> | undefined = getKey
    ? Promise.resolve(getKey)
    : undefined;
  const resolveKeys = () => {
    keys ??= (async () =>
      createRemoteJWKSet(
        new URL(
          oauth.jwksUrl ??
            (await discoverJwksUri(oauth.authorizationServers[0]))
        )
      ))().catch((error) => {
      keys = undefined;
      throw error;
    });
    return keys;
  };

  return async (request: http.IncomingMessage) => {
    const header = request.headers?.authorization;
    const value = Array.isArray(header) ? header[0] : header;
    const match = value?.match(/^Bearer +([^\s]+) *$/i);
    if (!match) {
      return undefined;
    }
    const { payload } = await jwtVerify(match[1], await resolveKeys(), {
      issuer: oauth.issuer,
      audience: oauth.resource,
      ...(oauth.algorithms ? { algorithms: oauth.algorithms } : {})
    });
    if (oauth.requiredScopes?.length) {
      const granted = tokenScopes(payload);
      const missing = oauth.requiredScopes.filter(
        (scope) => !granted.has(scope)
      );
      if (missing.length) {
        throw new McpInsufficientScopeError(missing);
      }
    }
    return { ...payload };
  };
}

const generatedOAuth = new WeakMap<object, ResolvedMcpOAuth>();

/** Records the OAuth settings a generated MCP server uses. */
export function setGeneratedMcpOAuth(
  mcpServer: object,
  oauth: ResolvedMcpOAuth | undefined
) {
  if (oauth) {
    generatedOAuth.set(mcpServer, oauth);
  }
}

/** The OAuth settings `generateMcpServer` resolved for this server, if any. */
export function getGeneratedMcpOAuth(
  mcpServer: object
): ResolvedMcpOAuth | undefined {
  return generatedOAuth.get(mcpServer);
}
