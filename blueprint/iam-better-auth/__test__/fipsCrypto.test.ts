import { afterEach, describe, expect, it, vi } from 'vitest';

// Toggle FIPS mode without a FIPS OpenSSL: only getFips is faked; PBKDF2,
// scrypt and the rest are the real node:crypto.
const fips = vi.hoisted(() => ({ on: false }));
vi.mock('node:crypto', async (importOriginal) => {
  const actual = await importOriginal<typeof import('node:crypto')>();
  return { ...actual, getFips: () => (fips.on ? 1 : 0) };
});

import {
  hashPassword,
  isFipsMode,
  jwksOptions,
  PBKDF2_ITERATIONS,
  PBKDF2_PREFIX,
  verifyPassword
} from '../domain/utils/fipsCrypto.util';

afterEach(() => {
  fips.on = false;
});

const ES384 = { alg: 'ES384' } as unknown as Parameters<typeof jwksOptions>[0];

describe('outside FIPS mode (Better Auth defaults, unchanged)', () => {
  it('hashes with scrypt and signs with the ES384 key config only', async () => {
    expect(isFipsMode()).toBe(false);
    const hash = await hashPassword('correct horse');
    expect(hash).toMatch(/^[0-9a-f]+:[0-9a-f]+$/);
    expect(await verifyPassword({ hash, password: 'correct horse' })).toBe(
      true
    );
    expect(await verifyPassword({ hash, password: 'wrong' })).toBe(false);
    expect(jwksOptions(ES384)).toEqual({ keyPairConfig: { alg: 'ES384' } });
  });
});

describe('in FIPS mode', () => {
  it('hashes with PBKDF2-HMAC-SHA256 at the OWASP iteration count', async () => {
    fips.on = true;
    const hash = await hashPassword('correct horse');
    expect(hash.startsWith(`${PBKDF2_PREFIX}${PBKDF2_ITERATIONS}$`)).toBe(true);
    expect(await verifyPassword({ hash, password: 'correct horse' })).toBe(
      true
    );
    expect(await verifyPassword({ hash, password: 'wrong' })).toBe(false);
  });

  it('still signs in users whose scrypt hash predates FIPS', async () => {
    const legacy = await hashPassword('old password');
    fips.on = true;
    expect(
      await verifyPassword({ hash: legacy, password: 'old password' })
    ).toBe(true);
    expect(await verifyPassword({ hash: legacy, password: 'nope' })).toBe(
      false
    );
  });

  it('PBKDF2 hashes keep working if the service leaves FIPS mode', async () => {
    fips.on = true;
    const hash = await hashPassword('portable');
    fips.on = false;
    expect(await verifyPassword({ hash, password: 'portable' })).toBe(true);
  });

  it('signs with ES384 and mints a new key over a stored EdDSA one', () => {
    fips.on = true;
    expect(jwksOptions(ES384)).toEqual({
      keyPairConfig: { alg: 'ES384' },
      keyPairConfigs: [{ alg: 'EdDSA' }],
      disablePrivateKeyEncryption: true
    });
  });

  it('rejects a malformed PBKDF2 hash', async () => {
    await expect(
      verifyPassword({ hash: `${PBKDF2_PREFIX}abc$$`, password: 'x' })
    ).rejects.toThrow('Invalid password hash');
  });
});
