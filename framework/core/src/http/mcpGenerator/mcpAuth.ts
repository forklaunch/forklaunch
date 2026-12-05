import http from 'http';
import { discriminateAuthMethod } from '../discriminateAuthMethod';
import { isBasicAuthMethod } from '../guards/isBasicAuthMethod';
import { isHmacMethod } from '../guards/isHmacMethod';
import { isJwtAuthMethod } from '../guards/isJwtAuthMethod';

/**
 * Checks the credential on a request to the MCP endpoint. Returns the
 * caller's identity, or `undefined` (or throws) to answer 401.
 */
export type McpAuthenticate = (
  request: http.IncomingMessage
) => Promise<Record<string, unknown> | undefined>;

/** Logger used for MCP startup messages; an OpenTelemetryCollector fits. */
export type McpLogger = {
  info: (message: string, ...args: unknown[]) => void;
  warn: (message: string, ...args: unknown[]) => void;
};

/**
 * A route's auth configuration as the MCP endpoint needs it: the route's own
 * auth merged over its router's global auth options, as the auth middleware
 * merges them.
 */
export type McpRouteAuth = Record<string, unknown> & {
  headerName?: string;
  tokenPrefix?: string;
};

/**
 * Lower-cased names of the headers that carry a route's credential. The
 * `authorization` header always counts, whatever the route declares.
 */
export function mcpAuthHeaderNames(auth?: {
  headerName?: string;
}): Set<string> {
  const names = new Set(['authorization']);
  if (auth?.headerName) {
    names.add(auth.headerName.toLowerCase());
  }
  return names;
}

/** Whether a route needs a credential: it declares auth and is not public. */
export function routeRequiresAuth(contractDetails: {
  access?: string;
  auth?: unknown;
}): boolean {
  return contractDetails.auth != null && contractDetails.access !== 'public';
}

function headerValue(
  headers: http.IncomingHttpHeaders | Headers | undefined,
  name: string
): string | undefined {
  if (!headers) {
    return undefined;
  }
  if (typeof (headers as Headers).get === 'function') {
    return (headers as Headers).get(name) ?? undefined;
  }
  const value = (headers as http.IncomingHttpHeaders)[name];
  return Array.isArray(value) ? value[0] : value;
}

/** Same credential source: two routes bound to the same keys and header. */
function sameCredentialSource(a: McpRouteAuth, b: McpRouteAuth): boolean {
  const fields = ['headerName', 'tokenPrefix', 'decodeResource'];
  if (fields.some((field) => a[field] !== b[field])) {
    return false;
  }
  if (isJwtAuthMethod(a) && isJwtAuthMethod(b)) {
    const ja = a.jwt as Record<string, unknown>;
    const jb = b.jwt as Record<string, unknown>;
    const keys = new Set([...Object.keys(ja), ...Object.keys(jb)]);
    return [...keys].every(
      (key) => JSON.stringify(ja[key]) === JSON.stringify(jb[key])
    );
  }
  if (isBasicAuthMethod(a) && isBasicAuthMethod(b)) {
    return a.basic.login === b.basic.login;
  }
  return false;
}

/**
 * Builds the MCP endpoint's default credential check from the auth of the
 * routes it exposes. A request passes when its credential verifies against
 * at least one of those routes' JWT or basic auth, exactly as the route's own
 * auth middleware would verify it (same header, prefix, keys, issuer and
 * audience). Roles, permissions and tenant checks are not applied here: each
 * route still applies them when its tool is called.
 *
 * Anything that cannot be verified (no credential, a bad one, a key that
 * cannot be fetched) is rejected, so the endpoint fails closed.
 */
export function createRouteMcpAuthenticate(
  routeAuths: McpRouteAuth[]
): McpAuthenticate {
  const sources: McpRouteAuth[] = [];
  for (const auth of routeAuths) {
    if (isHmacMethod(auth)) {
      continue;
    }
    if (!sources.some((source) => sameCredentialSource(source, auth))) {
      sources.push(auth);
    }
  }

  return async (request) => {
    for (const auth of sources) {
      const credential = headerValue(
        request.headers,
        (auth.headerName ?? 'authorization').toLowerCase()
      );
      if (!credential) {
        continue;
      }
      const [prefix, ...parts] = credential.split(' ');
      const [token] = parts;
      if (!prefix || !token) {
        continue;
      }
      try {
        const method = await discriminateAuthMethod(
          auth as unknown as Parameters<typeof discriminateAuthMethod>[0]
        );
        switch (method.type) {
          case 'jwt': {
            if (prefix !== (auth.tokenPrefix ?? 'Bearer')) {
              continue;
            }
            const payload =
              'decodeResource' in method.auth && method.auth.decodeResource
                ? await method.auth.decodeResource(token)
                : 'verificationFunction' in method.auth
                  ? await method.auth.verificationFunction(token)
                  : undefined;
            if (payload) {
              return { ...payload };
            }
            break;
          }
          case 'basic': {
            if (prefix !== (auth.tokenPrefix ?? 'Basic')) {
              continue;
            }
            if (method.auth.decodeResource) {
              const payload = await method.auth.decodeResource(token);
              if (payload) {
                return { ...payload };
              }
              break;
            }
            const [username, password] = Buffer.from(token, 'base64')
              .toString('utf-8')
              .split(':');
            if (username && password && method.auth.login(username, password)) {
              return { sub: username };
            }
            break;
          }
          case 'hmac':
            break;
        }
      } catch {
        // A credential that fails verification is simply not accepted.
      }
    }
    return undefined;
  };
}

const generatedAuthenticate = new WeakMap<object, McpAuthenticate>();

/** Records the credential check a generated MCP server requires. */
export function setGeneratedMcpAuthenticate(
  mcpServer: object,
  authenticate: McpAuthenticate | undefined
) {
  if (authenticate) {
    generatedAuthenticate.set(mcpServer, authenticate);
  }
}

/**
 * The credential check `generateMcpServer` settled on for this server, so
 * the HTTP handler applies the same one when none is passed to it.
 */
export function getGeneratedMcpAuthenticate(
  mcpServer: object
): McpAuthenticate | undefined {
  return generatedAuthenticate.get(mcpServer);
}
