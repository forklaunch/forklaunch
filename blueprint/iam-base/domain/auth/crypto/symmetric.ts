/**
 * AES-256-GCM envelope for anything iam-base encrypts itself
 * (plan/IAM-BASE-FIPS-AUTH.md section 6). Nothing in the current
 * configuration uses it on the wire (the cookie cache is off and OAuth state
 * is server-side); it exists so that any future encrypted cookie or state
 * uses an approved cipher instead of Better Auth's XChaCha20-Poly1305.
 *
 * Key = HKDF-SHA256(ikm = UTF-8 secret, salt = empty,
 *                   info = "forklaunch/iam-base/<purpose>/v1", L = 32).
 * Encoding: `v1.<base64url iv>.<base64url ciphertext||tag>`, 96-bit IV,
 * 128-bit tag.
 */
import {
  createCipheriv,
  createDecipheriv,
  hkdfSync,
  randomBytes
} from 'node:crypto';

const deriveKey = (secret: string, purpose: string) =>
  Buffer.from(
    hkdfSync(
      'sha256',
      Buffer.from(secret, 'utf8'),
      Buffer.alloc(0),
      Buffer.from(`forklaunch/iam-base/${purpose}/v1`, 'utf8'),
      32
    )
  );

export function sealValue(
  plaintext: string,
  secret: string,
  purpose: string
): string {
  const iv = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', deriveKey(secret, purpose), iv);
  const body = Buffer.concat([
    cipher.update(plaintext, 'utf8'),
    cipher.final(),
    cipher.getAuthTag()
  ]);
  return `v1.${iv.toString('base64url')}.${body.toString('base64url')}`;
}

/** Null for anything that does not open (wrong key, tampered, malformed). */
export function openValue(
  sealed: string,
  secret: string,
  purpose: string
): string | null {
  const [version, ivText, bodyText, extra] = sealed.split('.');
  if (version !== 'v1' || !ivText || !bodyText || extra !== undefined)
    return null;
  try {
    const iv = Buffer.from(ivText, 'base64url');
    const body = Buffer.from(bodyText, 'base64url');
    if (iv.length !== 12 || body.length < 16) return null;
    const decipher = createDecipheriv(
      'aes-256-gcm',
      deriveKey(secret, purpose),
      iv
    );
    decipher.setAuthTag(body.subarray(body.length - 16));
    return Buffer.concat([
      decipher.update(body.subarray(0, body.length - 16)),
      decipher.final()
    ]).toString('utf8');
  } catch {
    return null;
  }
}
