import type { Request, Response } from '@forklaunch/blueprint-core';
import type { OpenTelemetryCollector } from '@forklaunch/core/http';
import { getSuperAdminContext } from '@forklaunch/core/persistence';
import type { Metrics } from '@forklaunch/blueprint-monitoring';
import type { EntityManager } from '@mikro-orm/core';
import type {
  Request as ExpressRequest,
  Response as ExpressResponse
} from 'express';
import { resolveAuthConfig, type AuthConfig } from '../../domain/auth/config';
import type { AuthDeps } from '../../domain/auth/context';
import { createGatewayEmailSender } from '../../domain/auth/email';
import { assertFipsRuntime } from '../../domain/auth/fips';
import { SigningKeys } from '../../domain/auth/jwks';
import { handleAuthRequest } from '../../domain/auth/router';

/**
 * The framework's internal app (`app.internal`). Its Request and Response are
 * Express's or hyper-express's, depending on the app's HTTP framework, so the
 * handler takes the core aliases and reads them through Express's shape (the
 * same cast iam-better-auth's Better Auth handler uses).
 */
type InternalApp = {
  all(
    path: string,
    handler: (req: Request, res: Response) => Promise<void>
  ): unknown;
};

/**
 * Builds the auth API's dependencies. Refuses to start in FIPS environments
 * whose runtime is not in FIPS mode, with a short or missing secret in
 * production, or with conformance hooks enabled in production.
 */
export function createAuthDeps(
  orm: { em: { fork: () => unknown } },
  openTelemetryCollector: OpenTelemetryCollector<Metrics>,
  config: AuthConfig = resolveAuthConfig()
): AuthDeps {
  assertFipsRuntime();
  return {
    config,
    // forklaunch-tenancy: allow the auth API's accounts, sessions and signing keys belong to the IAM service, not a business tenant; every call runs under withEncryptionContext(AUTH_ENCRYPTION_CONTEXT) (domain/auth/router.ts)
    em: () => getSuperAdminContext(orm.em as EntityManager) as EntityManager,
    keys: new SigningKeys(),
    email: createGatewayEmailSender(config.emailGateway),
    fetch: (...args) => fetch(...args),
    log: (message, error) =>
      openTelemetryCollector.error(
        `${message}: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`
      )
  };
}

async function readBody(req: ExpressRequest): Promise<Record<string, unknown>> {
  const parsed = (req as { body?: unknown }).body;
  if (parsed && typeof parsed === 'object' && !Buffer.isBuffer(parsed))
    return parsed as Record<string, unknown>;
  let raw: string | undefined;
  if (typeof parsed === 'string') raw = parsed;
  else if (Buffer.isBuffer(parsed)) raw = parsed.toString('utf8');
  else if (!req.readableEnded && req.readable) {
    const chunks: Buffer[] = [];
    for await (const chunk of req) chunks.push(Buffer.from(chunk));
    raw = Buffer.concat(chunks).toString('utf8');
  }
  if (!raw) return {};
  const type = String(req.headers['content-type'] ?? '');
  if (type.includes('application/x-www-form-urlencoded'))
    return Object.fromEntries(new URLSearchParams(raw));
  try {
    const value = JSON.parse(raw);
    return value && typeof value === 'object' && !Array.isArray(value)
      ? value
      : {};
  } catch {
    return {};
  }
}

/** Mounts Better Auth wire-compatible auth under the configured base path. */
export function mountAuthRoutes(app: InternalApp, deps: AuthDeps) {
  const { basePath } = deps.config;
  const handler = async (coreReq: Request, coreRes: Response) => {
    const req = coreReq as unknown as ExpressRequest;
    const res = coreRes as unknown as ExpressResponse;
    const url = new URL(req.originalUrl ?? req.url, 'http://internal');
    const path = url.pathname.slice(basePath.length) || '/';
    const query: Record<string, string> = {};
    for (const [key, value] of url.searchParams)
      if (!(key in query)) query[key] = value;
    const headers: Record<string, string | undefined> = {};
    for (const [key, value] of Object.entries(req.headers))
      headers[key.toLowerCase()] = Array.isArray(value)
        ? value.join(', ')
        : value;
    const out = await handleAuthRequest(
      {
        method: req.method.toUpperCase(),
        path,
        query,
        headers,
        body: req.method === 'GET' ? {} : await readBody(req),
        ip: req.socket?.remoteAddress ?? null
      },
      deps
    );
    res.status(out.status);
    for (const [name, value] of out.headers) {
      if (name === 'access-control-expose-headers') {
        const existing = res.getHeader(name);
        res.setHeader(name, existing ? `${String(existing)}, ${value}` : value);
      } else res.setHeader(name, value);
    }
    if (out.cookies.length) res.setHeader('set-cookie', out.cookies);
    if (out.raw) {
      res.setHeader('content-type', out.raw.contentType);
      res.end(out.raw.body);
    } else if (out.json !== undefined) {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify(out.json));
    } else res.end();
  };
  app.all(basePath ? `${basePath}/{*any}` : '/{*any}', handler);
  if (basePath) app.all(basePath, handler);
}
