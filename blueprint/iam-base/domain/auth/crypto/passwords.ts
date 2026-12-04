/**
 * Password hashing for iam-base (plan/IAM-BASE-FIPS-AUTH.md section 7).
 *
 * New hashes: canonical `$pbkdf2-sha256$i=600000$<salt>$<key>` through
 * node:crypto PBKDF2-HMAC-SHA256 (the OpenSSL FIPS provider in FIPS mode).
 * Verification also accepts the legacy formats the contract lists; any hash
 * that is not canonical at 600,000+ iterations is replaced after a
 * successful sign-in.
 */
import { pbkdf2, randomBytes, timingSafeEqual } from 'node:crypto';
import { promisify } from 'node:util';
import { verifyArgon2id, verifyBetterAuthScrypt } from './legacyKdf';

const pbkdf2Async = promisify(pbkdf2);

export const PBKDF2_ITERATIONS = 600_000;
const SALT_BYTES = 16;
const KEY_BYTES = 32;
const MAX_ITERATIONS = 10_000_000;
export const PASSWORD_MIN_LENGTH = 8;
export const PASSWORD_MAX_LENGTH = 128;

export const CANONICAL_HASH =
  /^\$pbkdf2-sha256\$i=600000\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$/;
const PHC_PBKDF2 =
  /^\$pbkdf2-sha256\$i=(\d{1,9})(?:,l=(\d{1,4}))?\$([A-Za-z0-9+/]+={0,2})\$([A-Za-z0-9+/]+={0,2})$/;
const TS_BRANCH_PBKDF2 =
  /^pbkdf2-sha256\$(\d{1,9})\$([A-Za-z0-9+/]+={0,2})\$([A-Za-z0-9+/]+={0,2})$/;

const b64NoPad = (bytes: Buffer) => {
  const text = bytes.toString('base64');
  let end = text.length;
  while (end > 0 && text[end - 1] === '=') end--;
  return text.slice(0, end);
};
const nfkc = (password: string) => password.normalize('NFKC');

/** A fresh canonical hash of `password` (NFKC, UTF-8). */
export async function hashPassword(password: string): Promise<string> {
  const salt = randomBytes(SALT_BYTES);
  const key = await pbkdf2Async(
    Buffer.from(nfkc(password), 'utf8'),
    salt,
    PBKDF2_ITERATIONS,
    KEY_BYTES,
    'sha256'
  );
  return `$pbkdf2-sha256$i=${PBKDF2_ITERATIONS}$${b64NoPad(salt)}$${b64NoPad(key)}`;
}

async function pbkdf2Matches(
  password: Buffer,
  salt: Buffer,
  iterations: number,
  expected: Buffer
): Promise<boolean> {
  if (
    !Number.isInteger(iterations) ||
    iterations < 1 ||
    iterations > MAX_ITERATIONS ||
    expected.length < 16 ||
    expected.length > 64 ||
    salt.length < 1
  )
    return false;
  const actual = await pbkdf2Async(
    password,
    salt,
    iterations,
    expected.length,
    'sha256'
  );
  return timingSafeEqual(actual, expected);
}

export interface VerifyResult {
  valid: boolean;
  /** True when the stored hash should be replaced by a canonical one. */
  needsRehash: boolean;
}

/** Verifies `password` against a stored hash in any accepted format. Never throws. */
export async function verifyPassword(
  storedHash: string,
  password: string
): Promise<VerifyResult> {
  const fail = { valid: false, needsRehash: false };
  try {
    const normalized = nfkc(password);
    const phc = PHC_PBKDF2.exec(storedHash);
    if (phc) {
      const iterations = Number(phc[1]);
      if (phc[2] !== undefined && Number(phc[2]) !== 32) return fail;
      const salt = Buffer.from(phc[3], 'base64');
      const key = Buffer.from(phc[4], 'base64');
      const needsRehash =
        iterations < PBKDF2_ITERATIONS || !CANONICAL_HASH.test(storedHash);
      if (
        await pbkdf2Matches(
          Buffer.from(normalized, 'utf8'),
          salt,
          iterations,
          key
        )
      )
        return { valid: true, needsRehash };
      // Rust branch hashes written before NFKC: retry once with raw bytes.
      if (
        normalized !== password &&
        (await pbkdf2Matches(
          Buffer.from(password, 'utf8'),
          salt,
          iterations,
          key
        ))
      )
        return { valid: true, needsRehash: true };
      return fail;
    }
    const ts = TS_BRANCH_PBKDF2.exec(storedHash);
    if (ts) {
      const valid = await pbkdf2Matches(
        Buffer.from(normalized, 'utf8'),
        Buffer.from(ts[2], 'base64'),
        Number(ts[1]),
        Buffer.from(ts[3], 'base64')
      );
      return { valid, needsRehash: valid };
    }
    if (storedHash.startsWith('$argon2id$')) {
      const valid = await verifyArgon2id(storedHash, normalized);
      return { valid, needsRehash: valid };
    }
    if (storedHash.includes(':')) {
      const valid = await verifyBetterAuthScrypt(storedHash, normalized);
      return { valid, needsRehash: valid };
    }
    return fail;
  } catch {
    return fail;
  }
}
