import { scryptAsync } from '@noble/hashes/scrypt.js';
import { getFips, pbkdf2, randomBytes, timingSafeEqual } from 'node:crypto';
import { promisify } from 'node:util';
import {
  hashPassword as betterAuthHashPassword,
  verifyPassword as betterAuthVerifyPassword
} from 'better-auth/crypto';
import type { JWKOptions } from 'better-auth/plugins/jwt';

/**
 * FIPS 140 support for the IAM service.
 *
 * In a FIPS image (OpenSSL's validated `fips` provider only) Node refuses
 * Better Auth's two non-approved defaults:
 *  - Ed25519 JWT signing keys (EdDSA), and
 *  - scrypt password hashing.
 * Session JWTs are ES384 in every mode (see auth.ts), so a FIPS process only
 * has to replace a stored Ed25519 key, and hashes passwords with
 * PBKDF2-HMAC-SHA256 through the validated module. A process that is
 * not in FIPS mode keeps Better Auth's defaults exactly.
 *
 * Read from node:crypto directly rather than @forklaunch/core's isFipsMode so
 * this blueprint does not need a newer core release to build.
 */
export function isFipsMode(): boolean {
  try {
    return getFips() === 1;
  } catch {
    return false;
  }
}

const pbkdf2Async = promisify(pbkdf2);

/** Self-describing PBKDF2 hash: `pbkdf2-sha256$<iterations>$<salt b64>$<hash b64>`. */
export const PBKDF2_PREFIX = 'pbkdf2-sha256$';
/** OWASP Password Storage Cheat Sheet (2023+) minimum for PBKDF2-HMAC-SHA256. */
export const PBKDF2_ITERATIONS = 600_000;
const PBKDF2_SALT_BYTES = 16;
const PBKDF2_KEY_BYTES = 32;

/** Better Auth's scrypt parameters (@better-auth/utils password.node). */
const LEGACY_SCRYPT = { N: 16384, r: 16, p: 1, dkLen: 64 } as const;

async function pbkdf2Hash(password: string): Promise<string> {
  const salt = randomBytes(PBKDF2_SALT_BYTES);
  const key = await pbkdf2Async(
    password.normalize('NFKC'),
    salt,
    PBKDF2_ITERATIONS,
    PBKDF2_KEY_BYTES,
    'sha256'
  );
  return `${PBKDF2_PREFIX}${PBKDF2_ITERATIONS}$${salt.toString('base64')}$${key.toString('base64')}`;
}

async function pbkdf2Verify(hash: string, password: string): Promise<boolean> {
  const [iterationsText, saltText, keyText] = hash
    .slice(PBKDF2_PREFIX.length)
    .split('$');
  const iterations = Number(iterationsText);
  if (!Number.isInteger(iterations) || iterations < 1 || !saltText || !keyText)
    throw new Error('Invalid password hash');
  const expected = Buffer.from(keyText, 'base64');
  const actual = await pbkdf2Async(
    password.normalize('NFKC'),
    Buffer.from(saltText, 'base64'),
    iterations,
    expected.length,
    'sha256'
  );
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

/**
 * A Better Auth scrypt hash (`<salt hex>:<key hex>`), checked without
 * node:crypto's scrypt, which FIPS mode refuses. This is the pure-JS scrypt
 * from @noble/hashes (the same parameters), so it runs outside the validated
 * module: it only ever checks a hash made before the switch to FIPS, and the
 * user's next password change stores a PBKDF2 hash instead.
 */
async function legacyScryptVerify(
  hash: string,
  password: string
): Promise<boolean> {
  const [salt, keyHex] = hash.split(':');
  if (!salt || !keyHex) throw new Error('Invalid password hash');
  const actual = Buffer.from(
    await scryptAsync(password.normalize('NFKC'), salt, LEGACY_SCRYPT)
  );
  const expected = Buffer.from(keyHex, 'hex');
  return actual.length === expected.length && timingSafeEqual(actual, expected);
}

/**
 * New password hashes: PBKDF2-HMAC-SHA256 in FIPS mode, Better Auth's scrypt
 * otherwise (unchanged behaviour).
 */
export async function hashPassword(password: string): Promise<string> {
  return isFipsMode() ? pbkdf2Hash(password) : betterAuthHashPassword(password);
}

/**
 * Checks either format in either mode, so moving an IAM service into or out
 * of FIPS never locks anyone out.
 */
export async function verifyPassword({
  hash,
  password
}: {
  hash: string;
  password: string;
}): Promise<boolean> {
  if (hash.startsWith(PBKDF2_PREFIX)) return pbkdf2Verify(hash, password);
  return isFipsMode()
    ? legacyScryptVerify(hash, password)
    : betterAuthVerifyPassword({ hash, password });
}

/**
 * The JWT plugin's key options. Session JWTs are ES384 (ECDSA P-384,
 * FIPS-approved) in every mode; `keyPairConfig` is that primary key config.
 * Outside FIPS mode that is all.
 *
 * In FIPS mode a stored Ed25519 key cannot sign at all. Listing EdDSA under
 * `keyPairConfigs` is what makes Better Auth mint a fresh ES384 key when only
 * an EdDSA key is stored (see better-auth plugins/jwt/sign resolveSigningKey:
 * the latest key is skipped when its alg differs from the primary and is one
 * of the extra configs). The old key stays published in the JWKS, so tokens it
 * signed still verify where Ed25519 is available until they expire.
 *
 * The private key is stored without Better Auth's own XChaCha20 wrapping
 * (pure JS, outside the validated module): the `jwks.privateKey` column is
 * already encrypted by the framework with AES-256-GCM (compliance 'pci'),
 * which in a FIPS process runs in the validated module.
 */
export function jwksOptions(keyPairConfig: JWKOptions) {
  if (!isFipsMode()) return { keyPairConfig };
  return {
    keyPairConfig,
    keyPairConfigs: [{ alg: 'EdDSA' } as JWKOptions],
    disablePrivateKeyEncryption: true
  };
}
