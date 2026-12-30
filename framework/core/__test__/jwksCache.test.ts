import {
  exportJWK,
  generateKeyPair,
  SignJWT,
  type CryptoKey,
  type JWK
} from 'jose';
import { createServer, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
  vi
} from 'vitest';
import {
  discriminateAuthMethod,
  getCachedJwks
} from '../src/http/discriminateAuthMethod';

type SigningKey = { kid: string; privateKey: CryptoKey; jwk: JWK };

const MINUTE = 60 * 1000;

let server: Server;
let origin: string;
let current: SigningKey;
let next: SigningKey;
let stranger: SigningKey;

/** What the key endpoint answers; each test sets it. */
let answer: (res: ServerResponse) => void;
let fetches: number;
let url: string;
let testNumber = 0;

async function signingKey(kid: string): Promise<SigningKey> {
  const { privateKey, publicKey } = await generateKeyPair('RS256');
  return {
    kid,
    privateKey,
    jwk: { ...(await exportJWK(publicKey)), kid, alg: 'RS256' }
  };
}

const serveKeys =
  (keys: JWK[], cacheControl?: string) => (res: ServerResponse) => {
    res.writeHead(200, {
      'content-type': 'application/json',
      ...(cacheControl ? { 'cache-control': cacheControl } : {})
    });
    res.end(JSON.stringify({ keys }));
  };

const tokenFrom = (key: SigningKey, expiresAt: number | string = '10h') =>
  new SignJWT({})
    .setProtectedHeader({ alg: 'RS256', kid: key.kid })
    .setSubject('user-1')
    .setExpirationTime(expiresAt)
    .sign(key.privateKey);

/** Checks a token exactly as a request does: a fresh auth method each time. */
async function verify(token: string, jwksPublicKeyUrl = url) {
  const method = await discriminateAuthMethod({
    jwt: { jwksPublicKeyUrl }
  } as never);
  if (method.type !== 'jwt' || !('verificationFunction' in method.auth)) {
    throw new Error('expected a JWT verifier');
  }
  return method.auth.verificationFunction(token);
}

const advance = (ms: number) => vi.setSystemTime(Date.now() + ms);

beforeAll(async () => {
  [current, next, stranger] = await Promise.all([
    signingKey('current'),
    signingKey('next'),
    signingKey('stranger')
  ]);
  server = createServer((_req, res) => {
    fetches += 1;
    answer(res);
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

beforeEach(() => {
  // Only the clock: real sockets still need real timers.
  vi.useFakeTimers({ toFake: ['Date'] });
  fetches = 0;
  // The cache is per URL, so a new path starts each test with an empty one.
  url = `${origin}/jwks/${++testNumber}`;
  answer = serveKeys([current.jwk]);
});

afterEach(() => {
  vi.useRealTimers();
});

afterAll(async () => {
  server.closeAllConnections();
  await new Promise<void>((resolve) => server.close(() => resolve()));
});

describe('JWKS cache', () => {
  it('does not refetch for a flood of tokens signed with unknown keys', async () => {
    const real = await tokenFrom(current);
    const fake = await tokenFrom(stranger);
    await verify(real);

    for (let i = 0; i < 50; i++) {
      await expect(verify(fake)).rejects.toThrow();
    }
    expect(fetches).toBe(1);

    advance(31_000);
    for (let i = 0; i < 50; i++) {
      await expect(verify(fake)).rejects.toThrow();
    }
    expect(fetches).toBe(2);
  });

  it('keeps accepting real tokens while fake ones arrive and the endpoint refuses', async () => {
    const real = await tokenFrom(current);
    await verify(real);
    answer = (res) => {
      res.writeHead(429, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ message: 'Too many requests' }));
    };
    advance(31_000);
    await expect(verify(await tokenFrom(stranger))).rejects.toThrow();
    expect((await verify(real))?.sub).toBe('user-1');

    // The cached keys are past their TTL and still cannot be replaced.
    advance(10 * MINUTE);
    expect((await verify(real))?.sub).toBe('user-1');
  });

  it.each([
    ['an error page', 500, '<html>down</html>'],
    ['an error that looks like a key set', 500, '{"keys":[]}'],
    ['a body without keys', 200, '{"message":"hello"}'],
    ['an empty key set', 200, '{"keys":[]}'],
    ['an empty body', 200, '']
  ])('never replaces cached keys with %s', async (_name, status, body) => {
    const keys = await getCachedJwks(url);
    answer = (res) => {
      res.writeHead(status);
      res.end(body);
    };
    advance(6 * MINUTE);
    expect(await getCachedJwks(url)).toBe(keys);
    expect(fetches).toBe(2);
    // Within the cooldown the failing endpoint is left alone.
    expect(await getCachedJwks(url)).toBe(keys);
    expect(fetches).toBe(2);
  });

  it('stops trusting cached keys after a day of failures', async () => {
    await getCachedJwks(url);
    answer = (res) => res.writeHead(503).end();
    advance(25 * 60 * MINUTE);
    await expect(getCachedJwks(url)).rejects.toThrow(/status 503/);
  });

  it('recovers as soon as the endpoint does when no keys were ever cached', async () => {
    answer = (res) => res.writeHead(503).end();
    await expect(getCachedJwks(url)).rejects.toThrow(/status 503/);
    answer = serveKeys([current.jwk]);
    expect(await getCachedJwks(url)).toHaveLength(1);
  });

  it('accepts a token signed with a newly rotated key on the first request', async () => {
    await verify(await tokenFrom(current));
    answer = serveKeys([next.jwk, current.jwk]);
    advance(31_000);
    expect((await verify(await tokenFrom(next)))?.sub).toBe('user-1');
    expect(fetches).toBe(2);
  });

  it('does not refetch for an expired token signed with a known key', async () => {
    const expired = await tokenFrom(
      current,
      Math.floor(Date.now() / 1000) - 600
    );
    await getCachedJwks(url);
    advance(31_000);
    await expect(verify(expired)).rejects.toThrow(/exp/);
    expect(fetches).toBe(1);
  });

  it('shares one fetch between concurrent requests', async () => {
    const real = await tokenFrom(current);
    await Promise.all(Array.from({ length: 20 }, () => verify(real)));
    expect(fetches).toBe(1);
  });

  it('keeps the keys of two providers apart', async () => {
    await getCachedJwks(url);
    answer = serveKeys([stranger.jwk]);
    const other = `${url}/other`;
    expect((await getCachedJwks(other))[0].kid).toBe('stranger');
    expect((await getCachedJwks(url))[0].kid).toBe('current');
    await expect(verify(await tokenFrom(stranger))).rejects.toThrow();
  });

  it('honours max-age wherever it appears in cache-control', async () => {
    answer = serveKeys([current.jwk], 'public, max-age=3600, must-revalidate');
    await getCachedJwks(url);
    advance(59 * MINUTE);
    await getCachedJwks(url);
    expect(fetches).toBe(1);
    advance(2 * MINUTE);
    await getCachedJwks(url);
    expect(fetches).toBe(2);
  });
});
