import { getFips } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { BUILT_IN_ROLES, rolesAuthorize } from '../domain/auth/accessControl';
import { resolveAuthConfig } from '../domain/auth/config';
import {
  parseCookieHeader,
  serializeCookie,
  signCookieValue,
  verifySignedCookieValue
} from '../domain/auth/crypto/cookies';
import {
  decodeJwt,
  generateEs384KeyPair,
  signEs384,
  signHs256,
  verifyHs256,
  verifyWithJwk
} from '../domain/auth/crypto/jwt';
import { hashPassword, verifyPassword } from '../domain/auth/crypto/passwords';
import { randomString, sessionToken } from '../domain/auth/crypto/random';
import { openValue, sealValue } from '../domain/auth/crypto/symmetric';
import { assertFipsRuntime } from '../domain/auth/fips';

// Copies of the contract vectors shared with the Rust implementation
// (framework-rs/parity/iam-auth-conformance/vectors), kept here because
// generated projects get this directory without the monorepo.
const VECTORS = resolve(__dirname, 'vectors');
const CONTRACT_VECTORS = resolve(
  __dirname,
  '../../../framework-rs/parity/iam-auth-conformance/vectors'
);
const vectors = (name: string) =>
  JSON.parse(readFileSync(resolve(VECTORS, name), 'utf8'));

(existsSync(CONTRACT_VECTORS) ? describe : describe.skip)(
  'vector copies',
  () => {
    for (const name of readdirSync(VECTORS))
      it(`${name} matches the contract copy`, () => {
        expect(vectors(name)).toEqual(
          JSON.parse(readFileSync(resolve(CONTRACT_VECTORS, name), 'utf8'))
        );
      });
  }
);

describe('signed cookies (better-auth-cookies.json)', () => {
  const fixture = vectors('better-auth-cookies.json');
  for (const v of fixture.vectors) {
    it(`${JSON.stringify(v.value)} secure=${v.secure}`, () => {
      expect(signCookieValue(v.value, fixture.secret)).toBe(v.signedValue);
      const attrs = {
        path: '/',
        httpOnly: true,
        sameSite: 'Lax' as const,
        secure: v.secure
      };
      expect(
        serializeCookie(v.name, v.signedValue, { ...attrs, maxAge: 86400 })
      ).toBe(v.persistentSetCookie);
      expect(serializeCookie(v.name, v.signedValue, attrs)).toBe(
        v.transientSetCookie
      );
      expect(serializeCookie(v.name, '', { ...attrs, maxAge: 0 })).toBe(
        v.clearSetCookie
      );
      for (const p of v.parse) {
        const raw = parseCookieHeader(p.cookieHeader).get(v.name) ?? null;
        let decoded: string | null = raw;
        try {
          decoded = raw === null ? null : decodeURIComponent(raw);
        } catch {
          // undecodable values are compared raw
        }
        expect(decoded).toBe(p.rawValue);
        expect(verifySignedCookieValue(raw ?? undefined, fixture.secret)).toBe(
          p.verifiedToken
        );
      }
    });
  }
});

describe('passwords', () => {
  const fips = vectors('fips-passwords.json');
  for (const v of fips.vectors) {
    it(`fips-passwords.json ${v.format}`, async () => {
      expect(await verifyPassword(v.hash, fips.password)).toEqual({
        valid: true,
        needsRehash: v.rehashOnSignIn
      });
      expect((await verifyPassword(v.hash, fips.wrongPassword)).valid).toBe(
        false
      );
    });
  }

  const ba = vectors('better-auth-passwords.json');
  for (const v of ba.vectors) {
    it(`better-auth-passwords.json ${v.note}`, async () => {
      for (const [password, expected] of Object.entries(v.verify))
        expect((await verifyPassword(v.hash, password)).valid).toBe(expected);
      expect((await verifyPassword(v.hash, v.equivalentPassword)).valid).toBe(
        v.checks.equivalentVerifies
      );
    });
  }

  it('hashes to the canonical format and verifies NFKC-equivalent input', async () => {
    const hash = await hashPassword('café-Å');
    expect(hash).toMatch(
      /^\$pbkdf2-sha256\$i=600000\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$/
    );
    expect(await verifyPassword(hash, 'café-Å')).toEqual({
      valid: true,
      needsRehash: false
    });
  });

  it('rejects malformed or out-of-range hashes without throwing', async () => {
    for (const bad of [
      '',
      'nonsense',
      '$pbkdf2-sha256$i=0$AAAA$AAAA',
      '$pbkdf2-sha256$i=99999999$AAAA$AAAA',
      '$pbkdf2-sha256$i=1000,l=16$AAAAAAAAAAAAAAAAAAAAAA$AAAA',
      'zz:zz'
    ])
      expect(await verifyPassword(bad, 'whatever')).toEqual({
        valid: false,
        needsRehash: false
      });
  });
});

describe('JWT', () => {
  it('ES384 tokens verify against the published P-384 JWK', () => {
    const { privateKeyPem, publicJwk } = generateEs384KeyPair();
    expect(publicJwk).toMatchObject({ kty: 'EC', crv: 'P-384' });
    const token = signEs384({ sub: 'u1', exp: 2 }, 'kid-1', privateKeyPem);
    const decoded = decodeJwt(token);
    expect(decoded?.header).toEqual({ alg: 'ES384', kid: 'kid-1' });
    expect(decoded?.payload).toEqual({ sub: 'u1', exp: 2 });
    expect(decoded && verifyWithJwk(decoded, publicJwk)).toBe(true);
    const [h, p, sig] = token.split('.');
    const tampered = decodeJwt(
      `${h}.${p}.${sig[0] === 'A' ? 'B' : 'A'}${sig.slice(1)}`
    );
    expect(tampered && verifyWithJwk(tampered, publicJwk)).toBe(false);
  });

  it('an ES384 token only verifies as ES384 against a P-384 key', () => {
    const { privateKeyPem, publicJwk } = generateEs384KeyPair();
    const token = signEs384({ sub: 'u1' }, 'kid-1', privateKeyPem);
    const [, p, sig] = token.split('.');
    const relabelled = decodeJwt(
      `${Buffer.from('{"alg":"ES256","kid":"kid-1"}').toString('base64url')}.${p}.${sig}`
    );
    expect(relabelled && verifyWithJwk(relabelled, publicJwk)).toBe(false);
    const decoded = decodeJwt(token);
    expect(
      decoded && verifyWithJwk(decoded, { ...publicJwk, crv: 'P-256' })
    ).toBe(false);
  });

  it('HS256 email tokens: header {"alg":"HS256"}, expiry and forgery', () => {
    const token = signHs256({ email: 'a@b.c', exp: 100 }, 'secret');
    expect(token.split('.')[0]).toBe(
      Buffer.from('{"alg":"HS256"}').toString('base64url')
    );
    expect(verifyHs256(token, 'secret', 50)).toEqual({
      ok: true,
      payload: { email: 'a@b.c', exp: 100 }
    });
    expect(verifyHs256(token, 'secret', 100)).toEqual({
      ok: false,
      reason: 'expired'
    });
    expect(verifyHs256(token, 'other', 50)).toEqual({
      ok: false,
      reason: 'invalid'
    });
    expect(verifyHs256('a.b', 'secret')).toEqual({
      ok: false,
      reason: 'invalid'
    });
  });
});

describe('random and symmetric', () => {
  it('random strings use the requested alphabet and length', () => {
    expect(sessionToken()).toMatch(/^[A-Za-z0-9]{32}$/);
    expect(randomString(500, 'ab')).toMatch(/^[ab]{500}$/);
  });

  it('AES-256-GCM seal/open with purpose separation', () => {
    const sealed = sealValue('hello', 'secret', 'oauth-state');
    expect(openValue(sealed, 'secret', 'oauth-state')).toBe('hello');
    expect(openValue(sealed, 'secret', 'other')).toBeNull();
    expect(openValue(sealed, 'wrong', 'oauth-state')).toBeNull();
    const body = sealed.split('.')[2];
    const flipped = `${body[0] === 'A' ? 'B' : 'A'}${body.slice(1)}`;
    expect(
      openValue(sealed.replace(body, flipped), 'secret', 'oauth-state')
    ).toBeNull();
  });
});

describe('access control', () => {
  it('owner holds every built-in statement; viewer cannot create roles', () => {
    expect(rolesAuthorize(['owner'], BUILT_IN_ROLES.owner, new Map())).toBe(
      true
    );
    expect(rolesAuthorize(['viewer'], { ac: ['create'] }, new Map())).toBe(
      false
    );
  });

  it('custom roles grant their stored permissions; grants are unioned', () => {
    const custom = new Map([['auditor', { member: ['read'] }]]);
    expect(rolesAuthorize(['auditor'], { member: ['read'] }, custom)).toBe(
      true
    );
    expect(rolesAuthorize(['auditor'], { member: ['delete'] }, custom)).toBe(
      false
    );
    expect(rolesAuthorize(['auditor'], {}, custom)).toBe(false);
  });
});

describe('startup guards', () => {
  it('FORKLAUNCH_FIPS=1 refuses a non-FIPS runtime', () => {
    expect(() => assertFipsRuntime({})).not.toThrow();
    if (!getFips())
      expect(() => assertFipsRuntime({ FORKLAUNCH_FIPS: '1' })).toThrow(
        /not in FIPS mode/
      );
  });

  it('conformance hooks and short secrets are refused in production', () => {
    const prod = {
      NODE_ENV: 'production',
      BETTER_AUTH_URL: 'https://iam.example.com',
      BETTER_AUTH_SECRET: 'x'.repeat(32)
    };
    expect(() => resolveAuthConfig(prod)).not.toThrow();
    expect(resolveAuthConfig(prod).hooksToken).toBeNull();
    expect(() =>
      resolveAuthConfig({ ...prod, IAM_CONFORMANCE_HOOKS_TOKEN: 't' })
    ).toThrow(/production/);
    expect(() =>
      resolveAuthConfig({ ...prod, BETTER_AUTH_SECRET: 'short' })
    ).toThrow(/32 characters/);
    expect(() =>
      resolveAuthConfig({ ...prod, BETTER_AUTH_SECRET: '' })
    ).toThrow();
  });
});
