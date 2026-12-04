import { createHash, randomBytes } from 'node:crypto';

const ALPHANUMERIC =
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
const URL_SAFE = `${ALPHANUMERIC}-_`;

/**
 * Random string from the platform CSPRNG with rejection sampling: bytes at or
 * above the largest multiple of the alphabet size are discarded, so every
 * character is uniform (for 62 characters, bytes >= 248 are dropped).
 */
export function randomString(length: number, alphabet = ALPHANUMERIC): string {
  const limit = 256 - (256 % alphabet.length);
  let out = '';
  while (out.length < length) {
    for (const byte of randomBytes(Math.max(16, length * 2))) {
      if (byte >= limit) continue;
      out += alphabet[byte % alphabet.length];
      if (out.length === length) break;
    }
  }
  return out;
}

/** Session token: 32 characters of [A-Za-z0-9]. */
export const sessionToken = () => randomString(32);
/** OAuth state: 32 characters of [A-Za-z0-9_-]. */
export const oauthState = () => randomString(32, URL_SAFE);
/** PKCE verifier: 128 characters of [A-Za-z0-9_-]. */
export const pkceVerifier = () => randomString(128, URL_SAFE);
/** Password reset token: 24 characters of [A-Za-z0-9]. */
export const resetToken = () => randomString(24);

export const sha256Hex = (value: string) =>
  createHash('sha256').update(value, 'utf8').digest('hex');

export const pkceChallenge = (verifier: string) =>
  createHash('sha256').update(verifier, 'utf8').digest('base64url');
