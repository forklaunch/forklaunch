// Generates conformance vectors from the real installed Better Auth (read-only use of node_modules).
import { writeFileSync } from 'node:fs';
import { generateKeyPairSync } from 'node:crypto';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const [,, betterAuthDir, outDir] = process.argv;
const nm = path.dirname(betterAuthDir); // .../node_modules
const imp = (p) => import(pathToFileURL(p).href);
const crypto = await imp(path.join(betterAuthDir, 'dist/crypto/index.mjs'));
const cookies = await imp(path.join(nm, 'better-call/dist/cookies.mjs'));
const ctxmod = await imp(path.join(nm, 'better-call/dist/context.mjs'));
const sign = await imp(path.join(betterAuthDir, 'dist/plugins/jwt/sign.mjs'));
const jose = await imp(path.join(nm, 'jose/dist/webapi/index.js'));
const pkg = JSON.parse((await import('node:fs')).readFileSync(path.join(betterAuthDir, 'package.json'), 'utf8'));
const meta = { generator: 'framework-rs/parity/iam-auth-conformance/vectors/generate-better-auth-vectors.mjs', betterAuthVersion: pkg.version, generatedAt: new Date().toISOString() };

// 1. passwords
const pw = [];
for (const [password, equivalent, note] of [
  ['test-only-password', 'test-only-password', 'ascii'],
  ['café-Å', 'café-Å', 'NFKC: precomposed vs decomposed, Angstrom sign'],
  ['Ｆｏｒｋﬃ①', 'Forkffi1', 'NFKC: fullwidth, ffi ligature, circled digit'],
  ['🔐\u0000pass word', '🔐\u0000pass word', 'emoji, NUL, U+2028'],
  ['12345678', '12345678', 'minimum length 8'],
]) {
  const hash = await crypto.hashPassword(password);
  pw.push({ note, password, equivalentPassword: equivalent, hash,
    verify: { [password]: true, [equivalent]: true, [equivalent + '!']: await crypto.verifyPassword({ hash, password: equivalent + '!' }) },
    checks: { equivalentVerifies: await crypto.verifyPassword({ hash, password: equivalent }) } });
}
const malformed = ['', 'plaintext', ':key', 'salt:', 'salt:00', 'salt:' + 'g'.repeat(128)];
writeFileSync(path.join(outDir, 'better-auth-passwords.json'), JSON.stringify({ ...meta,
  format: 'hex(salt16):hex(scrypt(NFKC(password), saltHexText, N=16384,r=16,p=1,dkLen=64))',
  vectors: pw, malformedHashesMustFail: malformed }, null, 2));

// 2. cookies
const secret = 'fixture-cookie-secret-32-characters';
const cv = [];
for (const value of ['opaque-session-token', 'value.with.dots', 'unicode-é-🔐', "a b/+%=!'()*~", '', 'line\nseparator', 'AbCdEfGhIjKlMnOpQrStUvWxYz012345']) {
  for (const secure of [false, true]) {
    const name = `${secure ? '__Secure-' : ''}better-auth.session_token`;
    const opts = { path: '/', httpOnly: true, secure, sameSite: 'lax' };
    const entry = { value, secure, name,
      persistentSetCookie: await cookies.serializeSignedCookie(name, value, secret, { ...opts, maxAge: 86400 }),
      transientSetCookie: await cookies.serializeSignedCookie(name, value, secret, opts),
      clearSetCookie: cookies.serializeCookie(name, '', { ...opts, maxAge: 0 }) };
    entry.signedValue = entry.transientSetCookie.split(';')[0].slice(name.length + 1);
    entry.parse = [];
    for (const header of [`${name}=${entry.signedValue}`, `other=x; ${name}="${entry.signedValue}"; ${name}=duplicate`,
      `${name}=invalid; ${name}=${entry.signedValue}`, `${name}=${entry.signedValue}forged`, `${name}=%FF`, `${name}=%GG`, `${name}=%`, `${name}=valid%20then%GG`, `other=${entry.signedValue}`]) {
      const c = await ctxmod.createInternalContext({ headers: new Headers({ cookie: header }) }, { options: { method: 'GET' }, path: '/fixture' });
      entry.parse.push({ cookieHeader: header, rawValue: cookies.parseCookies(header).get(name) ?? null, verifiedToken: (await c.getSignedCookie(name, secret)) || null });
    }
    cv.push(entry);
  }
}
writeFileSync(path.join(outDir, 'better-auth-cookies.json'), JSON.stringify({ ...meta, secret,
  format: 'encodeURIComponent(value + "." + base64std(HMAC-SHA256(secret, value)))', vectors: cv }, null, 2));

// 3. JWT (Ed25519, configured definePayload mirroring the FL preset)
const { privateKey, publicKey } = generateKeyPairSync('ed25519');
const privJwk = privateKey.export({ format: 'jwk' }), pubJwk = publicKey.export({ format: 'jwk' });
const baseURL = 'http://localhost:3000';
const iat = 1800000000;
const kid = 'fixture-persistent-key-id';
const enc = await crypto.symmetricEncrypt({ key: secret, data: JSON.stringify(privJwk) });
const keyRow = { id: kid, alg: 'EdDSA', crv: 'Ed25519', createdAt: new Date(), publicKey: JSON.stringify(pubJwk), privateKey: JSON.stringify(enc) };
const options = {
  jwt: { definePayload: ({ user, session }) => ({ sessionId: session.id, email: user.email, activeOrganizationId: session.activeOrganizationId ?? null }) },
  adapter: { getJwks: async () => [keyRow] },
};
const jv = [];
for (const org of [null, 'organization-fixture-id']) {
  const ctx = { context: { options: { baseURL }, secretConfig: secret, session: {
    user: { id: 'user-fixture-id', email: 'fixture@example.test', name: 'Excluded' },
    session: { id: '33000000-0000-4000-8000-000000000001', activeOrganizationId: org } } } };
  const now = Date.now; Date.now = () => iat * 1000;
  let token; try { token = await sign.getJwtToken(ctx, options); } finally { Date.now = now; }
  const v = await jose.jwtVerify(token, await jose.importJWK({ ...pubJwk, alg: 'EdDSA' }, 'EdDSA'), { issuer: baseURL, audience: baseURL, currentDate: new Date(iat * 1000) });
  jv.push({ token, protectedHeader: v.protectedHeader, payload: v.payload });
}
writeFileSync(path.join(outDir, 'better-auth-jwt.json'), JSON.stringify({ ...meta, baseURL, secret,
  note: 'EdDSA tokens are deterministic; payload from a definePayload mirroring the FL preset (sub,sessionId,email,activeOrganizationId). exp = iat+900 (default 15m).',
  jwksResponse: { keys: [{ ...pubJwk, alg: 'EdDSA', kid }] }, jwksRow: keyRow,
  jwksRowNote: 'privateKey column = JSON.stringify(symmetricEncrypt(secret, JSON.stringify(privateJWK))) = JSON string of hex(nonce24||xchacha20poly1305 ct+tag), key=SHA-256(secret)',
  privateJwk: privJwk, vectors: jv }, null, 2));

// 4. symmetric encryption + random strings
const se = [];
for (const data of ['', '0', '012345', JSON.stringify({ a: 1 })]) se.push({ secret, plaintext: data, ciphertext: await crypto.symmetricEncrypt({ key: secret, data }) });
const versioned = { keys: new Map([[1, secret], [2, secret + '-v2']]), currentVersion: 2 };
se.push({ versionedKeys: { 1: secret, 2: secret + '-v2' }, currentVersion: 2, plaintext: 'hello', ciphertext: await crypto.symmetricEncrypt({ key: versioned, data: 'hello' }) });
writeFileSync(path.join(outDir, 'better-auth-symmetric.json'), JSON.stringify({ ...meta,
  format: 'hex(nonce24 || XChaCha20-Poly1305(key=SHA-256(utf8 secret), utf8 data)); versioned keys: "$ba$<version>$<hex>"', vectors: se }, null, 2));
console.log('ok', pkg.version);
