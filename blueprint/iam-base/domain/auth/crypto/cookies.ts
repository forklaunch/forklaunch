// Ported from Better Auth (MIT), better-call/src/crypto.ts and
// better-auth/src/cookies/index.ts: signed cookie values and Set-Cookie
// serialization, byte-compatible (plan/IAM-BASE-FIPS-AUTH.md section 3).
import { createHmac, timingSafeEqual } from 'node:crypto';

const hmacBase64 = (secret: string, value: string) =>
  createHmac('sha256', Buffer.from(secret, 'utf8'))
    .update(value, 'utf8')
    .digest('base64');

/** `encodeURIComponent(value + "." + base64(HMAC-SHA256(secret, value)))`. */
export function signCookieValue(value: string, secret: string): string {
  return encodeURIComponent(`${value}.${hmacBase64(secret, value)}`);
}

/**
 * Verifies a signed cookie value (as sent by the browser, URL-encoded).
 * Returns the inner value, or null for a missing, malformed or forged one.
 */
export function verifySignedCookieValue(
  raw: string | undefined,
  secret: string
): string | null {
  if (!raw) return null;
  let decoded: string;
  try {
    decoded = decodeURIComponent(raw);
  } catch {
    return null;
  }
  const dot = decoded.lastIndexOf('.');
  // An empty inner value never verifies (Better Auth returns null for it).
  if (dot < 1) return null;
  const value = decoded.slice(0, dot);
  const signature = decoded.slice(dot + 1);
  if (signature.length !== 44 || !signature.endsWith('=')) return null;
  const expected = Buffer.from(hmacBase64(secret, value), 'utf8');
  const actual = Buffer.from(signature, 'utf8');
  if (expected.length !== actual.length || !timingSafeEqual(expected, actual))
    return null;
  return value;
}

/** Parses a Cookie header. The first occurrence of a name wins; quotes are stripped. */
export function parseCookieHeader(
  header: string | undefined
): Map<string, string> {
  const cookies = new Map<string, string>();
  if (!header) return cookies;
  for (const part of header.split(';')) {
    const eq = part.indexOf('=');
    if (eq < 0) continue;
    const name = part.slice(0, eq).trim();
    let value = part.slice(eq + 1).trim();
    if (value.length >= 2 && value.startsWith('"') && value.endsWith('"'))
      value = value.slice(1, -1);
    if (name && !cookies.has(name)) cookies.set(name, value);
  }
  return cookies;
}

export interface CookieAttributes {
  maxAge?: number;
  path?: string;
  domain?: string;
  httpOnly?: boolean;
  sameSite?: 'Lax' | 'Strict' | 'None';
  secure?: boolean;
}

/** Same attribute order as Better Auth: Max-Age, Domain, Path, HttpOnly, Secure, SameSite. */
export function serializeCookie(
  name: string,
  value: string,
  attributes: CookieAttributes
): string {
  const parts = [`${name}=${value}`];
  if (attributes.maxAge !== undefined)
    parts.push(`Max-Age=${Math.floor(attributes.maxAge)}`);
  if (attributes.domain) parts.push(`Domain=${attributes.domain}`);
  parts.push(`Path=${attributes.path ?? '/'}`);
  if (attributes.httpOnly) parts.push('HttpOnly');
  if (attributes.secure) parts.push('Secure');
  if (attributes.sameSite) parts.push(`SameSite=${attributes.sameSite}`);
  return parts.join('; ');
}
