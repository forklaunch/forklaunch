import crypto from 'node:crypto';
import { readFileSync } from 'node:fs';
import * as path from 'node:path';
import {
  argon2idJs,
  blake2b,
  scryptJs,
  verifyArgon2id,
  verifyBetterAuthScrypt
} from '../domain/auth/crypto/legacyKdf';

const vectorsDir = path.join(__dirname, 'vectors');
const readVectors = (file: string) =>
  JSON.parse(readFileSync(path.join(vectorsDir, file), 'utf8'));

const fips = readVectors('fips-passwords.json') as {
  password: string;
  wrongPassword: string;
  vectors: { format: string; hash: string }[];
};
const betterAuth = readVectors('better-auth-passwords.json') as {
  vectors: { note: string; hash: string; verify: Record<string, boolean> }[];
  malformedHashesMustFail: string[];
};
const fipsHash = (format: string) =>
  fips.vectors.find((v) => v.format === format)!.hash;

const modes = [
  { name: 'node:crypto', forceJs: false },
  { name: 'JavaScript', forceJs: true }
];

describe('blake2b', () => {
  it('matches RFC 7693 for "abc"', () => {
    expect(blake2b(Buffer.from('abc'), 64).toString('hex')).toBe(
      'ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1' +
        '7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923'
    );
  });
});

describe('scryptJs', () => {
  it('matches the RFC 7914 vector', async () => {
    const key = await scryptJs(
      Buffer.from('password'),
      Buffer.from('NaCl'),
      1024,
      8,
      16,
      64
    );
    expect(key.toString('hex')).toBe(
      'fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b373162' +
        '2eaf30d92e22a3886ff109279d9830dac727afb94a83ee6d8360cbdfa2cc0640'
    );
  });
});

describe('argon2idJs', () => {
  it('matches the RFC 9106 argon2id vector (secret and associated data)', async () => {
    const tag = await argon2idJs({
      password: Buffer.alloc(32, 1),
      salt: Buffer.alloc(16, 2),
      secret: Buffer.alloc(8, 3),
      associatedData: Buffer.alloc(12, 4),
      memory: 32,
      passes: 3,
      parallelism: 4,
      tagLength: 32
    });
    expect(tag.toString('hex')).toBe(
      '0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659'
    );
  });

  const nodeArgon2 = (crypto as unknown as { argon2Sync?: unknown })
    .argon2Sync as
    | ((algorithm: string, params: Record<string, unknown>) => Buffer)
    | undefined;
  // Differential check against OpenSSL's argon2, which FIPS mode does not provide.
  // `cond ? it : it.skip` rather than vitest's it.runIf, so the file also
  // type-checks in apps generated with jest.
  (typeof nodeArgon2 === 'function' && crypto.getFips() !== 1
    ? it
    : it.skip
  ).each([1, 2, 3])(
    'matches node:crypto argon2 with p=%i and a long tag',
    async (parallelism) => {
      const params = {
        password: Buffer.from('cross-check'),
        salt: Buffer.from('0123456789abcdef'),
        memory: 64 * parallelism,
        passes: 2,
        parallelism,
        tagLength: 80
      };
      const expected = nodeArgon2!('argon2id', {
        message: params.password,
        nonce: params.salt,
        memory: params.memory,
        passes: params.passes,
        parallelism,
        tagLength: params.tagLength
      });
      expect((await argon2idJs(params)).equals(expected)).toBe(true);
    }
  );
});

describe.each(modes)('legacy verification ($name)', ({ forceJs }) => {
  it('verifies the fips-passwords Better Auth scrypt vector', async () => {
    const hash = fipsHash('better-auth-scrypt');
    expect(
      await verifyBetterAuthScrypt(hash, fips.password.normalize('NFKC'), {
        forceJs
      })
    ).toBe(true);
    expect(
      await verifyBetterAuthScrypt(hash, fips.wrongPassword.normalize('NFKC'), {
        forceJs
      })
    ).toBe(false);
  });

  it('verifies the fips-passwords Argon2id vector', async () => {
    const hash = fipsHash('argon2id');
    expect(
      await verifyArgon2id(hash, fips.password.normalize('NFKC'), { forceJs })
    ).toBe(true);
    expect(
      await verifyArgon2id(hash, fips.wrongPassword.normalize('NFKC'), {
        forceJs
      })
    ).toBe(false);
  });

  it.each(betterAuth.vectors.map((v) => [v.note, v] as const))(
    'verifies Better Auth 1.7.29 vector: %s',
    async (_note, vector) => {
      for (const [password, verifies] of Object.entries(vector.verify)) {
        expect(
          await verifyBetterAuthScrypt(
            vector.hash,
            password.normalize('NFKC'),
            { forceJs }
          )
        ).toBe(verifies);
      }
    }
  );

  it('rejects malformed scrypt hashes', async () => {
    for (const hash of betterAuth.malformedHashesMustFail)
      expect(
        await verifyBetterAuthScrypt(hash, 'test-only-password', { forceJs })
      ).toBe(false);
  });

  it('rejects malformed or out-of-limit Argon2id strings without throwing', async () => {
    const good = fipsHash('argon2id');
    const bad = [
      '',
      '$argon2i$v=19$m=19456,t=2,p=1$owfuKQYN/43MB86katyDuA$lOz9ns925PgXG9eMASxYI3xqWJXyNvG5vRn1Fcr2Dtc',
      good.replace('v=19', 'v=16'),
      good.replace('m=19456', 'm=262145'),
      good.replace('t=2', 't=11'),
      good.replace('p=1', 'p=17'),
      good.replace('m=19456', 'm=4'),
      good.slice(0, good.lastIndexOf('$')),
      `${good}$extra`
    ];
    for (const hash of bad)
      expect(await verifyArgon2id(hash, fips.password, { forceJs })).toBe(
        false
      );
  });
});
