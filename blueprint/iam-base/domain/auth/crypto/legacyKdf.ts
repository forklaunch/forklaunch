/**
 * Legacy password KDFs: Better Auth scrypt and Argon2id, for verification only.
 *
 * Contract: plan/IAM-BASE-FIPS-AUTH.md, sections 6 and 7. iam-base writes only
 * canonical PBKDF2-HMAC-SHA256 hashes. Hashes imported from Better Auth (scrypt)
 * or the Rust branch (Argon2id) are verified once, at the user's next sign-in,
 * and immediately replaced by a canonical PBKDF2 hash.
 *
 * Neither scrypt nor Argon2 is a FIPS-approved algorithm, and the OpenSSL FIPS
 * provider offers neither. Outside FIPS mode these functions use node:crypto
 * (`crypto.scrypt`, `crypto.argon2`). In FIPS mode, node:crypto refuses them, so
 * the self-contained implementations below run OUTSIDE the validated module:
 *   - scrypt: the PBKDF2-HMAC-SHA256 wrapper (1 iteration) is computed with
 *     node:crypto HMAC (inside the module); only Salsa20/8 BlockMix/ROMix runs
 *     in JavaScript. crypto.pbkdf2 is not used because the FIPS provider refuses
 *     fewer than 1000 iterations.
 *   - Argon2id (RFC 9106) with BLAKE2b (RFC 7693), entirely in JavaScript;
 *     there is no FIPS BLAKE2b.
 * They are used for nothing else: no new hash is ever produced with them.
 * The only dependency is node:crypto.
 */
import crypto from 'node:crypto';

export interface LegacyKdfOptions {
  /** Force the JavaScript implementation (tests; FIPS mode forces it anyway). */
  forceJs?: boolean;
}

const fipsMode = (): boolean => {
  try {
    return crypto.getFips() === 1;
  } catch {
    return false;
  }
};

const yieldToEventLoop = () =>
  new Promise<void>((resolve) => setImmediate(resolve));

// ------------------------------------------------------------------ scrypt

/** Better Auth 1.7.29 scrypt parameters. */
const BA_SCRYPT = { N: 16384, r: 16, p: 1, dkLen: 64 } as const;

/**
 * Better Auth scrypt: N=16384, r=16, p=1, dkLen=64 over UTF-8(password), with
 * the salt being the UTF-8 bytes of the 32-character hex text (not its decoded
 * bytes). The caller NFKC-normalizes the password.
 */
export async function scryptBetterAuth(
  passwordNfkc: string,
  saltHexText: string,
  options: LegacyKdfOptions = {}
): Promise<Buffer> {
  const password = Buffer.from(passwordNfkc, 'utf8');
  const salt = Buffer.from(saltHexText, 'utf8');
  const { N, r, p, dkLen } = BA_SCRYPT;
  if (!options.forceJs && !fipsMode()) {
    return new Promise<Buffer>((resolve, reject) =>
      crypto.scrypt(
        password,
        salt,
        dkLen,
        { N, r, p, maxmem: 128 * N * r * 2 },
        (error, key) => (error ? reject(error) : resolve(key))
      )
    );
  }
  return scryptJs(password, salt, N, r, p, dkLen);
}

/**
 * Verify a Better Auth `<32 hex>:<128 hex>` hash. Malformed hashes return
 * false without running the KDF. The comparison is constant-time over the hex
 * text, as Better Auth compares it.
 */
export async function verifyBetterAuthScrypt(
  hash: string,
  passwordNfkc: string,
  options: LegacyKdfOptions = {}
): Promise<boolean> {
  const match = /^([0-9a-f]{32}):([0-9a-f]{128})$/i.exec(hash);
  if (!match) return false;
  try {
    const key = await scryptBetterAuth(passwordNfkc, match[1], options);
    const expected = Buffer.from(match[2].toLowerCase(), 'utf8');
    const actual = Buffer.from(key.toString('hex'), 'utf8');
    return crypto.timingSafeEqual(actual, expected);
  } catch {
    return false;
  }
}

/** PBKDF2-HMAC-SHA256 with one iteration, built on node:crypto HMAC. */
function pbkdf2Sha256Once(
  password: Uint8Array,
  salt: Uint8Array,
  dkLen: number
): Buffer {
  const blocks = Math.ceil(dkLen / 32);
  const out = Buffer.alloc(blocks * 32);
  const counter = Buffer.alloc(4);
  for (let i = 1; i <= blocks; i++) {
    counter.writeUInt32BE(i, 0);
    crypto
      .createHmac('sha256', password)
      .update(salt)
      .update(counter)
      .digest()
      .copy(out, (i - 1) * 32);
  }
  return out.subarray(0, dkLen);
}

function salsa208(b: Uint32Array, x: Uint32Array): void {
  // b holds 16 words; x is scratch.
  x.set(b);
  for (let i = 0; i < 8; i += 2) {
    let t: number;
    t = (x[0] + x[12]) | 0;
    x[4] ^= (t << 7) | (t >>> 25);
    t = (x[4] + x[0]) | 0;
    x[8] ^= (t << 9) | (t >>> 23);
    t = (x[8] + x[4]) | 0;
    x[12] ^= (t << 13) | (t >>> 19);
    t = (x[12] + x[8]) | 0;
    x[0] ^= (t << 18) | (t >>> 14);
    t = (x[5] + x[1]) | 0;
    x[9] ^= (t << 7) | (t >>> 25);
    t = (x[9] + x[5]) | 0;
    x[13] ^= (t << 9) | (t >>> 23);
    t = (x[13] + x[9]) | 0;
    x[1] ^= (t << 13) | (t >>> 19);
    t = (x[1] + x[13]) | 0;
    x[5] ^= (t << 18) | (t >>> 14);
    t = (x[10] + x[6]) | 0;
    x[14] ^= (t << 7) | (t >>> 25);
    t = (x[14] + x[10]) | 0;
    x[2] ^= (t << 9) | (t >>> 23);
    t = (x[2] + x[14]) | 0;
    x[6] ^= (t << 13) | (t >>> 19);
    t = (x[6] + x[2]) | 0;
    x[10] ^= (t << 18) | (t >>> 14);
    t = (x[15] + x[11]) | 0;
    x[3] ^= (t << 7) | (t >>> 25);
    t = (x[3] + x[15]) | 0;
    x[7] ^= (t << 9) | (t >>> 23);
    t = (x[7] + x[3]) | 0;
    x[11] ^= (t << 13) | (t >>> 19);
    t = (x[11] + x[7]) | 0;
    x[15] ^= (t << 18) | (t >>> 14);
    t = (x[0] + x[3]) | 0;
    x[1] ^= (t << 7) | (t >>> 25);
    t = (x[1] + x[0]) | 0;
    x[2] ^= (t << 9) | (t >>> 23);
    t = (x[2] + x[1]) | 0;
    x[3] ^= (t << 13) | (t >>> 19);
    t = (x[3] + x[2]) | 0;
    x[0] ^= (t << 18) | (t >>> 14);
    t = (x[5] + x[4]) | 0;
    x[6] ^= (t << 7) | (t >>> 25);
    t = (x[6] + x[5]) | 0;
    x[7] ^= (t << 9) | (t >>> 23);
    t = (x[7] + x[6]) | 0;
    x[4] ^= (t << 13) | (t >>> 19);
    t = (x[4] + x[7]) | 0;
    x[5] ^= (t << 18) | (t >>> 14);
    t = (x[10] + x[9]) | 0;
    x[11] ^= (t << 7) | (t >>> 25);
    t = (x[11] + x[10]) | 0;
    x[8] ^= (t << 9) | (t >>> 23);
    t = (x[8] + x[11]) | 0;
    x[9] ^= (t << 13) | (t >>> 19);
    t = (x[9] + x[8]) | 0;
    x[10] ^= (t << 18) | (t >>> 14);
    t = (x[15] + x[14]) | 0;
    x[12] ^= (t << 7) | (t >>> 25);
    t = (x[12] + x[15]) | 0;
    x[13] ^= (t << 9) | (t >>> 23);
    t = (x[13] + x[12]) | 0;
    x[14] ^= (t << 13) | (t >>> 19);
    t = (x[14] + x[13]) | 0;
    x[15] ^= (t << 18) | (t >>> 14);
  }
  for (let i = 0; i < 16; i++) b[i] = (b[i] + x[i]) | 0;
}

/** scrypt BlockMix: b (32r words) -> y (32r words). */
function blockMix(
  b: Uint32Array,
  y: Uint32Array,
  r: number,
  t: Uint32Array,
  scratch: Uint32Array
): void {
  t.set(b.subarray((2 * r - 1) * 16, 2 * r * 16));
  for (let i = 0; i < 2 * r; i++) {
    for (let k = 0; k < 16; k++) t[k] ^= b[i * 16 + k];
    salsa208(t, scratch);
    // Even blocks go to the first half, odd blocks to the second.
    const dest = ((i & 1) * r + (i >> 1)) * 16;
    y.set(t, dest);
  }
}

function bytesToWordsLE(bytes: Uint8Array, offset: number, words: Uint32Array) {
  for (let i = 0; i < words.length; i++) {
    const o = offset + i * 4;
    words[i] =
      bytes[o] |
      (bytes[o + 1] << 8) |
      (bytes[o + 2] << 16) |
      (bytes[o + 3] << 24);
  }
}

function wordsToBytesLE(words: Uint32Array, bytes: Uint8Array, offset: number) {
  for (let i = 0; i < words.length; i++) {
    const w = words[i];
    const o = offset + i * 4;
    bytes[o] = w & 0xff;
    bytes[o + 1] = (w >>> 8) & 0xff;
    bytes[o + 2] = (w >>> 16) & 0xff;
    bytes[o + 3] = (w >>> 24) & 0xff;
  }
}

/** Generic scrypt (RFC 7914) with the Salsa20/8 core in JavaScript. */
export async function scryptJs(
  password: Uint8Array,
  salt: Uint8Array,
  N: number,
  r: number,
  p: number,
  dkLen: number
): Promise<Buffer> {
  if (!Number.isInteger(N) || N < 2 || (N & (N - 1)) !== 0)
    throw new RangeError('scrypt N must be a power of two above 1');
  if (r < 1 || p < 1 || r * p >= 1 << 30)
    throw new RangeError('scrypt r and p out of range');
  const blockWords = 32 * r;
  const b = pbkdf2Sha256Once(password, salt, p * 128 * r);
  const x = new Uint32Array(blockWords);
  const y = new Uint32Array(blockWords);
  const t = new Uint32Array(16);
  const scratch = new Uint32Array(16);
  const v = new Uint32Array(blockWords * N);
  for (let chunk = 0; chunk < p; chunk++) {
    bytesToWordsLE(b, chunk * 128 * r, x);
    for (let i = 0; i < N; i++) {
      v.set(x, i * blockWords);
      blockMix(x, y, r, t, scratch);
      x.set(y);
      if ((i & 1023) === 1023) await yieldToEventLoop();
    }
    for (let i = 0; i < N; i++) {
      const j = x[(2 * r - 1) * 16] & (N - 1);
      const base = j * blockWords;
      for (let k = 0; k < blockWords; k++) x[k] ^= v[base + k];
      blockMix(x, y, r, t, scratch);
      x.set(y);
      if ((i & 1023) === 1023) await yieldToEventLoop();
    }
    wordsToBytesLE(x, b, chunk * 128 * r);
  }
  return pbkdf2Sha256Once(password, b, dkLen);
}

// ------------------------------------------------------------------ BLAKE2b

const BLAKE2B_IV = new Uint32Array([
  0xf3bcc908, 0x6a09e667, 0x84caa73b, 0xbb67ae85, 0xfe94f82b, 0x3c6ef372,
  0x5f1d36f1, 0xa54ff53a, 0xade682d1, 0x510e527f, 0x2b3e6c1f, 0x9b05688c,
  0xfb41bd6b, 0x1f83d9ab, 0x137e2179, 0x5be0cd19
]);

const SIGMA = [
  [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
  [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
  [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
  [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
  [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
  [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
  [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
  [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
  [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
  [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0]
];

/** v[a] += v[b] (64-bit words as lo/hi pairs at 2a, 2a+1). */
function add64(v: Uint32Array, a: number, b: number) {
  const lo = v[a] + v[b];
  v[a + 1] = v[a + 1] + v[b + 1] + (lo >= 0x100000000 ? 1 : 0);
  v[a] = lo;
}
function add64m(v: Uint32Array, a: number, mlo: number, mhi: number) {
  const lo = v[a] + mlo;
  v[a + 1] = v[a + 1] + mhi + (lo >= 0x100000000 ? 1 : 0);
  v[a] = lo;
}
/** v[d] = rotr64(v[d] ^ v[a], n) for n in {32, 24, 16, 63}. */
function xorRotr(v: Uint32Array, d: number, a: number, n: number) {
  const lo = v[d] ^ v[a];
  const hi = v[d + 1] ^ v[a + 1];
  if (n === 32) {
    v[d] = hi;
    v[d + 1] = lo;
  } else if (n === 63) {
    v[d] = (lo << 1) | (hi >>> 31);
    v[d + 1] = (hi << 1) | (lo >>> 31);
  } else {
    v[d] = (lo >>> n) | (hi << (32 - n));
    v[d + 1] = (hi >>> n) | (lo << (32 - n));
  }
}

function blake2bCompress(
  h: Uint32Array,
  block: Uint8Array,
  counter: number,
  last: boolean
) {
  const v = new Uint32Array(32);
  const m = new Uint32Array(32);
  bytesToWordsLE(block, 0, m);
  v.set(h, 0);
  v.set(BLAKE2B_IV, 16);
  v[24] ^= counter >>> 0;
  v[25] ^= Math.floor(counter / 0x100000000);
  if (last) {
    v[28] = ~v[28];
    v[29] = ~v[29];
  }
  const g = (
    a: number,
    b: number,
    c: number,
    d: number,
    x: number,
    y: number
  ) => {
    add64(v, a, b);
    add64m(v, a, m[x], m[x + 1]);
    xorRotr(v, d, a, 32);
    add64(v, c, d);
    xorRotr(v, b, c, 24);
    add64(v, a, b);
    add64m(v, a, m[y], m[y + 1]);
    xorRotr(v, d, a, 16);
    add64(v, c, d);
    xorRotr(v, b, c, 63);
  };
  for (let round = 0; round < 12; round++) {
    const s = SIGMA[round % 10];
    g(0, 8, 16, 24, s[0] * 2, s[1] * 2);
    g(2, 10, 18, 26, s[2] * 2, s[3] * 2);
    g(4, 12, 20, 28, s[4] * 2, s[5] * 2);
    g(6, 14, 22, 30, s[6] * 2, s[7] * 2);
    g(0, 10, 20, 30, s[8] * 2, s[9] * 2);
    g(2, 12, 22, 24, s[10] * 2, s[11] * 2);
    g(4, 14, 16, 26, s[12] * 2, s[13] * 2);
    g(6, 8, 18, 28, s[14] * 2, s[15] * 2);
  }
  for (let i = 0; i < 16; i++) h[i] ^= v[i] ^ v[i + 16];
}

/** Unkeyed BLAKE2b with a 1..64-byte digest (RFC 7693). */
export function blake2b(input: Uint8Array, outLen: number): Buffer {
  if (outLen < 1 || outLen > 64) throw new RangeError('BLAKE2b outLen');
  const h = new Uint32Array(BLAKE2B_IV);
  h[0] ^= 0x01010000 ^ outLen;
  const block = new Uint8Array(128);
  let offset = 0;
  while (input.length - offset > 128) {
    block.set(input.subarray(offset, offset + 128));
    offset += 128;
    blake2bCompress(h, block, offset, false);
  }
  block.fill(0);
  block.set(input.subarray(offset));
  blake2bCompress(h, block, input.length, true);
  const out = Buffer.alloc(64);
  wordsToBytesLE(h, out, 0);
  return out.subarray(0, outLen);
}

// ------------------------------------------------------------------ Argon2id

const le32 = (n: number) => {
  const b = Buffer.alloc(4);
  b.writeUInt32LE(n >>> 0, 0);
  return b;
};

/** Argon2 variable-length hash H'. */
function hPrime(input: Uint8Array, outLen: number): Buffer {
  const x = Buffer.concat([le32(outLen), input]);
  if (outLen <= 64) return blake2b(x, outLen);
  const r = Math.ceil(outLen / 32) - 2;
  const out = Buffer.alloc(outLen);
  let v = blake2b(x, 64);
  v.copy(out, 0, 0, 32);
  for (let i = 1; i < r; i++) {
    v = blake2b(v, 64);
    v.copy(out, i * 32, 0, 32);
  }
  blake2b(v, outLen - 32 * r).copy(out, r * 32);
  return out;
}

/** 64-bit add with BlaMka: v[a] = v[a] + v[b] + 2 * lo32(v[a]) * lo32(v[b]). */
function blamka(v: Uint32Array, a: number, b: number) {
  const xl = v[a];
  const yl = v[b];
  // Exact 32x32 -> 64 product.
  const al = xl & 0xffff;
  const ah = xl >>> 16;
  const bl = yl & 0xffff;
  const bh = yl >>> 16;
  const lh = al * bh;
  const hl = ah * bl;
  const mid = ((al * bl) >>> 16) + (lh & 0xffff) + (hl & 0xffff);
  let ph = ah * bh + (lh >>> 16) + (hl >>> 16) + (mid >>> 16);
  let pl = Math.imul(xl, yl) >>> 0;
  ph = ((ph << 1) | (pl >>> 31)) >>> 0;
  pl = (pl << 1) >>> 0;
  const lo = xl + yl + pl;
  const carry = lo >= 0x200000000 ? 2 : lo >= 0x100000000 ? 1 : 0;
  v[a + 1] = v[a + 1] + v[b + 1] + ph + carry;
  v[a] = lo;
}

function gbBlamka(v: Uint32Array, a: number, b: number, c: number, d: number) {
  blamka(v, a, b);
  xorRotr(v, d, a, 32);
  blamka(v, c, d);
  xorRotr(v, b, c, 24);
  blamka(v, a, b);
  xorRotr(v, d, a, 16);
  blamka(v, c, d);
  xorRotr(v, b, c, 63);
}

/** Argon2 permutation P over 16 64-bit words named by their word indices. */
function permute(v: Uint32Array, w: number[]) {
  const i = w.map((x) => x * 2);
  gbBlamka(v, i[0], i[4], i[8], i[12]);
  gbBlamka(v, i[1], i[5], i[9], i[13]);
  gbBlamka(v, i[2], i[6], i[10], i[14]);
  gbBlamka(v, i[3], i[7], i[11], i[15]);
  gbBlamka(v, i[0], i[5], i[10], i[15]);
  gbBlamka(v, i[1], i[6], i[11], i[12]);
  gbBlamka(v, i[2], i[7], i[8], i[13]);
  gbBlamka(v, i[3], i[4], i[9], i[14]);
}

const ROW_WORDS: number[][] = [];
const COLUMN_WORDS: number[][] = [];
for (let i = 0; i < 8; i++) {
  ROW_WORDS.push(Array.from({ length: 16 }, (_, k) => 16 * i + k));
  const column: number[] = [];
  for (let k = 0; k < 8; k++) column.push(16 * k + 2 * i, 16 * k + 2 * i + 1);
  COLUMN_WORDS.push(column);
}

const BLOCK_WORDS32 = 256;

/**
 * Argon2 compression into `mem[next]`: R = mem[prev] ^ mem[ref];
 * next = P(R) ^ R (^ old next when withXor).
 */
function fillBlock(
  mem: Uint32Array,
  prev: number,
  ref: number,
  next: number,
  withXor: boolean,
  r: Uint32Array,
  tmp: Uint32Array
) {
  const p = prev * BLOCK_WORDS32;
  const q = ref * BLOCK_WORDS32;
  const n = next * BLOCK_WORDS32;
  for (let k = 0; k < BLOCK_WORDS32; k++) r[k] = mem[p + k] ^ mem[q + k];
  tmp.set(r);
  if (withXor) for (let k = 0; k < BLOCK_WORDS32; k++) tmp[k] ^= mem[n + k];
  for (const row of ROW_WORDS) permute(r, row);
  for (const column of COLUMN_WORDS) permute(r, column);
  for (let k = 0; k < BLOCK_WORDS32; k++) mem[n + k] = tmp[k] ^ r[k];
}

/** 32x32 -> high 32 bits of the product. */
function mulHi(x: number, y: number): number {
  const al = x & 0xffff;
  const ah = x >>> 16;
  const bl = y & 0xffff;
  const bh = y >>> 16;
  const lh = al * bh;
  const hl = ah * bl;
  const mid = ((al * bl) >>> 16) + (lh & 0xffff) + (hl & 0xffff);
  return (ah * bh + (lh >>> 16) + (hl >>> 16) + (mid >>> 16)) >>> 0;
}

export interface Argon2idParams {
  password: Uint8Array;
  salt: Uint8Array;
  /** Memory in KiB. */
  memory: number;
  passes: number;
  parallelism: number;
  tagLength: number;
  secret?: Uint8Array;
  associatedData?: Uint8Array;
}

/** Argon2id v1.3 (RFC 9106) in JavaScript. */
export async function argon2idJs(params: Argon2idParams): Promise<Buffer> {
  const {
    password,
    salt,
    memory,
    passes,
    parallelism: lanes,
    tagLength
  } = params;
  const secret = params.secret ?? new Uint8Array(0);
  const ad = params.associatedData ?? new Uint8Array(0);
  if (lanes < 1 || passes < 1 || tagLength < 4 || memory < 8 * lanes)
    throw new RangeError('Argon2 parameters out of range');
  const h0 = blake2b(
    Buffer.concat([
      le32(lanes),
      le32(tagLength),
      le32(memory),
      le32(passes),
      le32(0x13),
      le32(2),
      le32(password.length),
      password,
      le32(salt.length),
      salt,
      le32(secret.length),
      secret,
      le32(ad.length),
      ad
    ]),
    64
  );
  const segmentLength = Math.floor(memory / (4 * lanes));
  const laneLength = segmentLength * 4;
  const blockCount = laneLength * lanes;
  const mem = new Uint32Array(blockCount * BLOCK_WORDS32);
  const r = new Uint32Array(BLOCK_WORDS32);
  const tmp = new Uint32Array(BLOCK_WORDS32);
  const loadBlock = (index: number, bytes: Uint8Array) => {
    const words = new Uint32Array(BLOCK_WORDS32);
    bytesToWordsLE(bytes, 0, words);
    mem.set(words, index * BLOCK_WORDS32);
  };
  for (let lane = 0; lane < lanes; lane++) {
    loadBlock(
      lane * laneLength,
      hPrime(Buffer.concat([h0, le32(0), le32(lane)]), 1024)
    );
    loadBlock(
      lane * laneLength + 1,
      hPrime(Buffer.concat([h0, le32(1), le32(lane)]), 1024)
    );
  }

  // Address generation scratch: [zero, input, address] blocks appended.
  const addr = new Uint32Array(3 * BLOCK_WORDS32);
  const ZERO = 0;
  const INPUT = 1;
  const ADDRESS = 2;
  const nextAddresses = () => {
    addr[INPUT * BLOCK_WORDS32 + 12] += 1; // input word 6 (counter), low half
    fillBlock(addr, ZERO, INPUT, ADDRESS, false, r, tmp);
    fillBlock(addr, ZERO, ADDRESS, ADDRESS, false, r, tmp);
  };

  let steps = 0;
  for (let pass = 0; pass < passes; pass++) {
    for (let slice = 0; slice < 4; slice++) {
      for (let lane = 0; lane < lanes; lane++) {
        const independent = pass === 0 && slice < 2;
        if (independent) {
          addr.fill(0);
          const base = INPUT * BLOCK_WORDS32;
          addr[base] = pass;
          addr[base + 2] = lane;
          addr[base + 4] = slice;
          addr[base + 6] = blockCount;
          addr[base + 8] = passes;
          addr[base + 10] = 2;
        }
        let start = 0;
        if (pass === 0 && slice === 0) {
          start = 2;
          if (independent) nextAddresses();
        }
        let curr = lane * laneLength + slice * segmentLength + start;
        let prev = curr % laneLength === 0 ? curr + laneLength - 1 : curr - 1;
        for (let i = start; i < segmentLength; i++, curr++, prev++) {
          if (curr % laneLength === 1) prev = curr - 1;
          let j1: number;
          let j2: number;
          if (independent) {
            if (i % 128 === 0) nextAddresses();
            const w = ADDRESS * BLOCK_WORDS32 + (i % 128) * 2;
            j1 = addr[w];
            j2 = addr[w + 1];
          } else {
            j1 = mem[prev * BLOCK_WORDS32];
            j2 = mem[prev * BLOCK_WORDS32 + 1];
          }
          const refLane = pass === 0 && slice === 0 ? lane : j2 % lanes;
          const sameLane = refLane === lane;
          let areaSize: number;
          if (pass === 0) {
            if (slice === 0) areaSize = i - 1;
            else if (sameLane) areaSize = slice * segmentLength + i - 1;
            else areaSize = slice * segmentLength + (i === 0 ? -1 : 0);
          } else if (sameLane) areaSize = laneLength - segmentLength + i - 1;
          else areaSize = laneLength - segmentLength + (i === 0 ? -1 : 0);
          const x = mulHi(j1, j1);
          const relative = areaSize - 1 - mulHi(areaSize, x);
          const startPosition =
            pass !== 0 && slice !== 3 ? (slice + 1) * segmentLength : 0;
          const refIndex = (startPosition + relative) % laneLength;
          fillBlock(
            mem,
            prev,
            refLane * laneLength + refIndex,
            curr,
            pass !== 0,
            r,
            tmp
          );
          if ((++steps & 1023) === 0) await yieldToEventLoop();
        }
      }
    }
  }

  const final = new Uint32Array(BLOCK_WORDS32);
  for (let lane = 0; lane < lanes; lane++) {
    const base = (lane * laneLength + laneLength - 1) * BLOCK_WORDS32;
    for (let k = 0; k < BLOCK_WORDS32; k++) final[k] ^= mem[base + k];
  }
  const finalBytes = Buffer.alloc(1024);
  wordsToBytesLE(final, finalBytes, 0);
  return hPrime(finalBytes, tagLength);
}

type NodeArgon2 = (
  algorithm: 'argon2id',
  parameters: {
    message: Uint8Array;
    nonce: Uint8Array;
    parallelism: number;
    tagLength: number;
    memory: number;
    passes: number;
  },
  callback: (error: Error | null, key: Buffer) => void
) => void;

const ARGON2_PHC =
  /^\$argon2id\$v=(\d+)\$m=(\d+),t=(\d+),p=(\d+)\$([A-Za-z0-9+/]+)\$([A-Za-z0-9+/]+)$/;

/**
 * Verify an Argon2id PHC string. Unsupported versions, parameters beyond the
 * limits (m > 262144 KiB, t > 10, p > 16) and malformed strings return false.
 */
export async function verifyArgon2id(
  phc: string,
  passwordNfkc: string,
  options: LegacyKdfOptions = {}
): Promise<boolean> {
  try {
    const match = ARGON2_PHC.exec(phc);
    if (!match) return false;
    const [version, memory, passes, parallelism] = match
      .slice(1, 5)
      .map((n) => Number(n));
    if (version !== 19) return false;
    if (parallelism < 1 || parallelism > 16) return false;
    if (passes < 1 || passes > 10) return false;
    if (memory < 8 * parallelism || memory > 262144) return false;
    const salt = Buffer.from(match[5], 'base64');
    const expected = Buffer.from(match[6], 'base64');
    if (salt.length < 8 || expected.length < 4) return false;
    const message = Buffer.from(passwordNfkc, 'utf8');
    const nodeArgon2 = (crypto as unknown as { argon2?: NodeArgon2 }).argon2;
    let actual: Buffer | undefined;
    if (!options.forceJs && !fipsMode() && typeof nodeArgon2 === 'function') {
      actual = await new Promise<Buffer | undefined>((resolve) => {
        try {
          nodeArgon2(
            'argon2id',
            {
              message,
              nonce: salt,
              parallelism,
              tagLength: expected.length,
              memory,
              passes
            },
            (error, key) => resolve(error ? undefined : key)
          );
        } catch {
          resolve(undefined);
        }
      });
    }
    actual ??= await argon2idJs({
      password: message,
      salt,
      memory,
      passes,
      parallelism,
      tagLength: expected.length
    });
    return (
      actual.length === expected.length &&
      crypto.timingSafeEqual(actual, expected)
    );
  } catch {
    return false;
  }
}
