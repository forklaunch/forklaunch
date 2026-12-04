import type { JWK } from 'jose';
import { afterEach, describe, expect, it, vi } from 'vitest';

const fips = vi.hoisted(() => ({ on: false }));
vi.mock('node:crypto', async (importOriginal) => {
  const actual = await importOriginal<typeof import('node:crypto')>();
  return { ...actual, getFips: () => (fips.on ? 1 : 0) };
});

import { assertFipsRuntime, isFipsMode } from '../src/environment';
import { publicKeyUsable } from '../src/http/jwtAlgorithms';

const ed25519: JWK = { kty: 'OKP', crv: 'Ed25519', x: 'x' };
const p256: JWK = { kty: 'EC', crv: 'P-256', x: 'x', y: 'y' };
const rsa: JWK = { kty: 'RSA', n: 'n', e: 'AQAB' };

afterEach(() => {
  fips.on = false;
});

describe('isFipsMode', () => {
  it('follows node:crypto getFips', () => {
    expect(isFipsMode()).toBe(false);
    fips.on = true;
    expect(isFipsMode()).toBe(true);
  });
});

describe('publicKeyUsable', () => {
  it('keeps every key outside FIPS mode', () => {
    for (const key of [ed25519, p256, rsa])
      expect(publicKeyUsable(key)).toBe(true);
  });

  it('drops Ed25519 (OKP) keys in FIPS mode, keeps EC and RSA', () => {
    fips.on = true;
    expect(publicKeyUsable(ed25519)).toBe(false);
    expect(publicKeyUsable(p256)).toBe(true);
    expect(publicKeyUsable(rsa)).toBe(true);
  });
});

describe('assertFipsRuntime', () => {
  it('does nothing when FORKLAUNCH_FIPS is not set', () => {
    expect(() => assertFipsRuntime({})).not.toThrow();
    expect(() => assertFipsRuntime({ FORKLAUNCH_FIPS: '0' })).not.toThrow();
  });

  it('refuses a non-FIPS runtime in a FIPS environment', () => {
    expect(() => assertFipsRuntime({ FORKLAUNCH_FIPS: '1' })).toThrow(
      /requires FIPS 140 validated cryptography/
    );
    expect(() => assertFipsRuntime({ FORKLAUNCH_FIPS: 'true' })).toThrow();
  });

  it('starts when the runtime is in FIPS mode', () => {
    fips.on = true;
    expect(() => assertFipsRuntime({ FORKLAUNCH_FIPS: '1' })).not.toThrow();
  });
});
