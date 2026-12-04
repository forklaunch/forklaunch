/**
 * Runtime configuration of the auth API (plan/IAM-BASE-FIPS-AUTH.md section 2).
 */
import { DEFAULT_SECRET } from './constants';

export interface GoogleConfig {
  clientId: string;
  clientSecret: string;
  redirectURI: string;
}

export interface AuthConfig {
  /** Service base URL origin plus base path, no trailing slash. */
  authBaseURL: string;
  /** Auth base path, e.g. `/api/auth` ('' when mounted at the root). */
  basePath: string;
  /** Origin of the base URL: JWT `iss` and `aud`. */
  issuer: string;
  secret: string;
  secure: boolean;
  cookiePrefix: string;
  trustedOrigins: string[];
  google: GoogleConfig | null;
  /** PLATFORM_GATEWAY_URL, INSTANCE_ID and INSTANCE_HMAC_KEY are all set. */
  emailGateway: boolean;
  /** Conformance hooks token (section 14); null when hooks are disabled. */
  hooksToken: string | null;
  production: boolean;
}

type Env = Record<string, string | undefined>;

const nonEmpty = (value: string | undefined) =>
  value !== undefined && value.trim() !== '' ? value : undefined;

export function isProduction(env: Env = process.env): boolean {
  return env.NODE_ENV === 'production' || env.ENV === 'production';
}

export function resolveAuthConfig(env: Env = process.env): AuthConfig {
  const production = isProduction(env);
  const baseURL =
    nonEmpty(env.BETTER_AUTH_URL) ??
    (() => {
      const protocol = env.PROTOCOL ?? 'http';
      const host = env.HOST ?? 'localhost';
      const port = env.PORT ?? '8000';
      const publicHost = host === '0.0.0.0' ? 'localhost' : host;
      return `${protocol}://${publicHost}:${port}`;
    })();
  const url = new URL(baseURL);
  // A path inside BETTER_AUTH_URL overrides the base path (Better Auth's rule).
  const urlPath = url.pathname.replace(/\/+$/, '');
  const basePath = (
    urlPath ||
    (env.BETTER_AUTH_BASE_PATH ?? '/api/auth')
  ).replace(/\/+$/, '');
  const issuer = url.origin;

  const secret =
    nonEmpty(env.BETTER_AUTH_SECRET) ??
    nonEmpty(env.AUTH_SECRET) ??
    (production ? undefined : DEFAULT_SECRET);
  if (!secret || (production && secret.length < 32))
    throw new Error(
      'BETTER_AUTH_SECRET (or AUTH_SECRET) must be set to at least 32 characters in production.'
    );

  const corsOrigins = (env.CORS_ORIGINS ?? '')
    .split(',')
    .map((origin) => origin.trim())
    .filter(Boolean);

  const clientId = nonEmpty(env.GOOGLE_CLIENT_ID);
  const clientSecret = nonEmpty(env.GOOGLE_CLIENT_SECRET);
  const authBaseURL = `${issuer}${basePath}`;

  const hooksToken = nonEmpty(env.IAM_CONFORMANCE_HOOKS_TOKEN) ?? null;
  if (hooksToken && production)
    throw new Error(
      'IAM_CONFORMANCE_HOOKS_TOKEN is set in production. Conformance hooks are test-only; unset it.'
    );

  return {
    authBaseURL,
    basePath,
    issuer,
    secret,
    secure: url.protocol === 'https:',
    cookiePrefix:
      url.protocol === 'https:' ? '__Secure-better-auth.' : 'better-auth.',
    trustedOrigins: [...new Set([...corsOrigins, issuer])],
    google:
      clientId && clientSecret
        ? {
            clientId,
            clientSecret,
            redirectURI: `${authBaseURL}/callback/google`
          }
        : null,
    emailGateway: Boolean(
      nonEmpty(env.PLATFORM_GATEWAY_URL) &&
      nonEmpty(env.INSTANCE_ID) &&
      nonEmpty(env.INSTANCE_HMAC_KEY)
    ),
    hooksToken,
    production
  };
}

// Ported from Better Auth (MIT), better-auth/src/auth/trusted-origins.ts:
// exact origins, or patterns with `*` / `?` wildcards.
function wildcardToRegExp(pattern: string): RegExp {
  const escaped = pattern
    .replace(/[.+^${}()|[\]\\]/g, '\\$&')
    .replace(/\*/g, '.*')
    .replace(/\?/g, '.');
  return new RegExp(`^${escaped}$`, 'i');
}

export function matchesOriginPattern(origin: string, pattern: string): boolean {
  if (pattern.includes('*') || pattern.includes('?')) {
    if (pattern.includes('://')) return wildcardToRegExp(pattern).test(origin);
    try {
      return wildcardToRegExp(pattern).test(new URL(origin).host);
    } catch {
      return false;
    }
  }
  try {
    return new URL(origin).origin === new URL(pattern).origin;
  } catch {
    return false;
  }
}

/**
 * Better Auth's isTrustedOrigin: a relative path (single leading `/`) when
 * allowed, or an absolute URL whose origin matches a trusted origin.
 */
export function isTrustedOrigin(
  config: Pick<AuthConfig, 'trustedOrigins'>,
  url: string,
  { allowRelativePaths }: { allowRelativePaths: boolean }
): boolean {
  if (allowRelativePaths && url.startsWith('/') && !url.startsWith('//'))
    return /^\/(?!\/|\\)[^\s]*$/.test(url) && !url.includes('://');
  return config.trustedOrigins.some((pattern) =>
    matchesOriginPattern(url, pattern)
  );
}
