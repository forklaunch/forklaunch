import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { exportJWK, generateKeyPair, JWK } from 'jose';
import { createHmac } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import {
  createAppTokenSigner,
  createAppTokenVerifier,
  generateAppTokenKey,
  supportsMlDsa
} from '../src/http/appTokens';
import { discriminateAuthMethod } from '../src/http/discriminateAuthMethod';
import { jwtAlgorithmsForPublicKey } from '../src/http/jwtAlgorithms';

// ML-DSA in Web Crypto needs Node 24.7+ (generated apps run Node 26).
const mlDsa = await supportsMlDsa();

const FIXTURES = join(
  __dirname,
  '../../../framework-rs/crates/core/src/auth/ml_dsa_fixtures'
);
const fixture = (name: string) =>
  readFileSync(join(FIXTURES, name), 'utf8').trim();
/** The compact JWS for an RFC 7515 flattened vector (no private key kept). */
const vectorToken = (name: string) => {
  const { protected: header, payload, signature } = JSON.parse(fixture(name));
  return `${header}.${payload}.${signature}`;
};

const ISSUER = 'https://issuer.fixture';
const AUDIENCE = 'fixture-api';
const b64 = (value: string | Buffer) =>
  Buffer.from(value).toString('base64url');

async function signerFor(algorithm: 'ML-DSA-65' | 'ES384') {
  const { privateJwk, publicJwk } = await generateAppTokenKey({
    algorithm,
    keyId: `${algorithm}-key`
  });
  const signer = await createAppTokenSigner({
    privateJwk,
    issuer: ISSUER,
    audience: AUDIENCE
  });
  return { signer, publicJwk, privateJwk };
}

const verifierFor = (keys: JWK[], algorithms?: string[]) =>
  createAppTokenVerifier({
    jwks: keys,
    issuer: ISSUER,
    audience: AUDIENCE,
    algorithms
  });

describe('app tokens: ES384', () => {
  it('round-trips and publishes only the public key', async () => {
    const { signer, publicJwk } = await signerFor('ES384');
    expect(signer.algorithm).toBe('ES384');
    const [published] = signer.jwks().keys;
    expect(published).toMatchObject({ kty: 'EC', crv: 'P-384', alg: 'ES384' });
    expect(published).not.toHaveProperty('d');
    const token = await signer.sign({ sub: 'user-1' });
    const payload = await verifierFor([publicJwk])(token);
    expect(payload).toMatchObject({
      sub: 'user-1',
      iss: ISSUER,
      aud: AUDIENCE
    });
    expect(typeof payload.jti).toBe('string');
  });
});

describe.runIf(mlDsa)('app tokens: ML-DSA-65 (RFC 9964)', () => {
  it('is the default, round-trips, and publishes an AKP key without priv', async () => {
    const { privateJwk } = await generateAppTokenKey({ keyId: 'k1' });
    expect(privateJwk).toMatchObject({ kty: 'AKP', alg: 'ML-DSA-65' });
    // RFC 9964 §4: priv is the 32-byte seed.
    expect(Buffer.from(privateJwk.priv as string, 'base64url')).toHaveLength(
      32
    );
    const signer = await createAppTokenSigner({
      privateJwk,
      issuer: ISSUER,
      audience: AUDIENCE
    });
    const [published] = signer.jwks().keys;
    expect(published).toMatchObject({
      kty: 'AKP',
      alg: 'ML-DSA-65',
      kid: 'k1'
    });
    expect(published).not.toHaveProperty('priv');
    const token = await signer.sign({ sub: 'user-1' });
    expect(
      JSON.parse(Buffer.from(token.split('.')[0], 'base64url').toString())
    ).toEqual({ alg: 'ML-DSA-65', typ: 'JWT', kid: 'k1' });
    expect(await verifierFor(signer.jwks().keys)(token)).toMatchObject({
      sub: 'user-1'
    });
  });

  it('is too large for a cookie but fits the bearer limit', async () => {
    const { signer } = await signerFor('ML-DSA-65');
    const token = await signer.sign({
      sub: 'user-1',
      roles: ['member'],
      permissions: ['users:read']
    });
    expect(Buffer.from(token.split('.')[2], 'base64url')).toHaveLength(3309);
    expect(token.length).toBeGreaterThan(4096);
    expect(token.length).toBeLessThan(6 * 1024);
    // Claims that would push it past 8 KB are refused at signing.
    await expect(
      signer.sign({ sub: 'user-1', blob: 'x'.repeat(4000) })
    ).rejects.toThrow(/bearer limit/);
  });

  it('rejects tampering, wrong keys, and claim failures', async () => {
    const { signer, publicJwk } = await signerFor('ML-DSA-65');
    const { publicJwk: otherKey } = await signerFor('ML-DSA-65');
    const verify = verifierFor([publicJwk]);
    const token = await signer.sign({ sub: 'user-1' });
    await expect(verifierFor([otherKey])(token)).rejects.toThrow();
    const [header, , signature] = token.split('.');
    const forged = `${header}.${b64(
      JSON.stringify({
        sub: 'admin',
        exp: 4102444800,
        iss: ISSUER,
        aud: AUDIENCE
      })
    )}.${signature}`;
    await expect(verify(forged)).rejects.toThrow();
    await expect(
      verify(await signer.sign({ sub: 'user-1' }, { audience: 'other-api' }))
    ).rejects.toThrow();
    await expect(
      verify(await signer.sign({ sub: 'user-1' }, { expiresIn: -60 }))
    ).rejects.toThrow();
  });

  it('refuses algorithm confusion', async () => {
    const { signer, publicJwk } = await signerFor('ML-DSA-65');
    const { publicJwk: es384Key } = await signerFor('ES384');
    const token = await signer.sign({ sub: 'user-1' });
    const [, payload, signature] = token.split('.');

    // The ML-DSA signature relabelled as another algorithm.
    for (const alg of [
      'ES384',
      'EdDSA',
      'RS256',
      'HS256',
      'none',
      'ML-DSA-44',
      'ML-DSA-87'
    ]) {
      const relabelled = `${b64(JSON.stringify({ alg, kid: publicJwk.kid }))}.${payload}.${signature}`;
      await expect(
        verifierFor([publicJwk, es384Key])(relabelled)
      ).rejects.toThrow();
    }

    // HMAC "signed" with the public key's bytes.
    const signingInput = `${b64(JSON.stringify({ alg: 'HS256' }))}.${payload}`;
    const hmac = createHmac('sha256', publicJwk.pub as string)
      .update(signingInput)
      .digest('base64url');
    await expect(
      verifierFor([publicJwk])(`${signingInput}.${hmac}`)
    ).rejects.toThrow();

    // An AKP key verifies only ML-DSA, and only the one its alg names.
    expect(jwtAlgorithmsForPublicKey(publicJwk)).toEqual(['ML-DSA-65']);
    expect(() =>
      jwtAlgorithmsForPublicKey({ ...publicJwk, alg: 'RS256' })
    ).toThrow(/No usable JWT algorithm/);
    expect(() =>
      jwtAlgorithmsForPublicKey({ ...publicJwk, alg: undefined })
    ).toThrow(/No usable JWT algorithm/);
    expect(() =>
      jwtAlgorithmsForPublicKey(publicJwk, ['EdDSA', 'ES384'])
    ).toThrow(/No usable JWT algorithm/);
    // A classical allow-list refuses the ML-DSA token outright.
    expect(() => verifierFor([publicJwk], ['ES384'])).toThrow();

    // An ES384 token is not accepted by the ML-DSA key and vice versa.
    const { signer: es384 } = await signerFor('ES384');
    await expect(
      verifierFor([publicJwk])(await es384.sign({ sub: 'user-1' }))
    ).rejects.toThrow();
  });

  it('verifies tokens signed by the Rust framework', async () => {
    const verify = createAppTokenVerifier({
      jwks: JSON.parse(fixture('rust-public.jwk.json')),
      issuer: ISSUER,
      audience: AUDIENCE,
      algorithms: ['ML-DSA-65']
    });
    expect(await verify(vectorToken('rust-signed.vector.json'))).toMatchObject({
      sub: 'user-1',
      tenant_id: 'tenant-a'
    });
  });

  it('signs tokens the Rust fixture key verifies the same way (Node fixture)', async () => {
    const verify = createAppTokenVerifier({
      jwks: JSON.parse(fixture('node-public.jwk.json')),
      issuer: ISSUER,
      audience: AUDIENCE
    });
    expect(await verify(vectorToken('node-signed.vector.json'))).toMatchObject({
      sub: 'user-1'
    });
  });

  it('is accepted by the framework JWT auth from a JWKS public key', async () => {
    const { signer, publicJwk } = await signerFor('ML-DSA-65');
    const { type, auth } = await discriminateAuthMethod({
      jwt: { jwksPublicKey: publicJwk, issuer: ISSUER, audience: AUDIENCE }
    } as never);
    expect(type).toBe('jwt');
    const verify = (
      auth as { verificationFunction: (t: string) => Promise<unknown> }
    ).verificationFunction;
    expect(await verify(await signer.sign({ sub: 'user-1' }))).toMatchObject({
      sub: 'user-1'
    });
  });
});

describe('app token key validation', () => {
  it('refuses keys that are not ML-DSA-65 or P-384', async () => {
    const ed = await generateKeyPair('EdDSA', { extractable: true });
    const p256 = await generateKeyPair('ES256', { extractable: true });
    for (const privateJwk of [
      { ...(await exportJWK(ed.privateKey)), kid: 'ed' },
      { ...(await exportJWK(p256.privateKey)), kid: 'p256' }
    ]) {
      await expect(
        createAppTokenSigner({ privateJwk, issuer: ISSUER, audience: AUDIENCE })
      ).rejects.toThrow(/ML-DSA-65 .* or ES384/);
    }
    const { publicJwk } = await signerFor('ES384');
    await expect(
      createAppTokenSigner({
        privateJwk: publicJwk,
        issuer: ISSUER,
        audience: AUDIENCE
      })
    ).rejects.toThrow();
    expect(() => verifierFor([])).toThrow();
  });

  it('rejects a token whose kid names a different key', async () => {
    const { signer } = await signerFor('ES384');
    const { publicJwk: other } = await signerFor('ES384');
    await expect(
      verifierFor([other])(await signer.sign({ sub: 'user-1' }))
    ).rejects.toThrow();
  });
});
