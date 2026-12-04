#!/usr/bin/env node
// Black-box conformance suite for the iam-base FIPS auth contract.
// Contract: plan/IAM-BASE-FIPS-AUTH.md. Every check carries one tag:
//   wire  the behavior must match Better Auth 1.7.29 as configured by iam-better-auth
//   fips  the behavior deliberately differs from Better Auth (FIPS crypto, test hooks)
// The suite only talks HTTP to the service under test. It needs no database.
//
// Usage (see the contract, section "Conformance suite"):
//   npm ci --prefix framework-rs/parity/iam-auth-conformance
//   IAM_BASE_URL=http://localhost:8000 node framework-rs/parity/iam-auth-conformance/conformance.mjs
//
// Environment:
//   IAM_BASE_URL                 service origin (required), e.g. http://localhost:8000
//   IAM_AUTH_BASE_PATH           auth base path, default /api/auth
//   IAM_TRUSTED_ORIGIN           an origin in the service's CORS_ORIGINS, default http://localhost:3001
//   IAM_EXPECTED_ISSUER          JWT iss and aud, default the origin of IAM_BASE_URL
//   IAM_CONFORMANCE_TAGS         comma list of tags to run, default "wire" (add "fips" for iam-base)
//   IAM_EXPECT_FIPS=1            run fips checks that need a FIPS service (ES384, PBKDF2)
//   IAM_CONFORMANCE_SECRET       the service's BETTER_AUTH_SECRET; enables the cookie HMAC byte check
//   IAM_GOOGLE_CLIENT_ID         the service's GOOGLE_CLIENT_ID; enables the Google sign-in start checks
//   IAM_CONFORMANCE_HOOKS_TOKEN  enables the contract's test-only hooks under {base}/__conformance
//   IAM_CONFORMANCE_REFERENCE_PSQL
//                                baseline only: a psql command line for the reference Better Auth
//                                database (e.g. "docker exec -i iamc-pg psql -U postgresql -d db").
//                                Implements the verify-email hook for the reference, which has no hooks.
//   IAM_CONFORMANCE_EMAIL_MOCK_URL
//                                base URL of the ForkLaunch gateway mock the service sends email through
//                                (framework/core bin/gateway-mock, GET /__mock/email/messages). Set it
//                                when the service has the email gateway configured; leave it unset when
//                                it has none, and the suite checks that email features are disabled.
//   IAM_CONFORMANCE_REPORT       optional path; writes a JSON report with every result
//   IAM_CONFORMANCE_VERBOSE=1    print request/response details for failures
import { execFileSync } from 'node:child_process';
import { createHmac } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createLocalJWKSet, decodeProtectedHeader, jwtVerify } from 'jose';

const here = dirname(fileURLToPath(import.meta.url));
const env = process.env;
if (!env.IAM_BASE_URL) {
  console.error('Set IAM_BASE_URL, e.g. IAM_BASE_URL=http://localhost:8000');
  process.exit(2);
}
const SERVICE = env.IAM_BASE_URL.replace(/\/+$/, '');
const BASE_PATH = (env.IAM_AUTH_BASE_PATH ?? '/api/auth').replace(/\/+$/, '');
const BASE = SERVICE + BASE_PATH;
const ORIGIN = env.IAM_TRUSTED_ORIGIN ?? 'http://localhost:3001';
const ISSUER = env.IAM_EXPECTED_ISSUER ?? new URL(SERVICE).origin;
const TAGS = new Set((env.IAM_CONFORMANCE_TAGS ?? 'wire').split(',').map((t) => t.trim()).filter(Boolean));
const EXPECT_FIPS = env.IAM_EXPECT_FIPS === '1';
const SECRET = env.IAM_CONFORMANCE_SECRET;
const GOOGLE_CLIENT_ID = env.IAM_GOOGLE_CLIENT_ID;
const HOOKS_TOKEN = env.IAM_CONFORMANCE_HOOKS_TOKEN;
const REFERENCE_PSQL = env.IAM_CONFORMANCE_REFERENCE_PSQL;
const EMAIL_MOCK = env.IAM_CONFORMANCE_EMAIL_MOCK_URL?.replace(/\/+$/, '');
const VERBOSE = env.IAM_CONFORMANCE_VERBOSE === '1';
const SECURE = new URL(SERVICE).protocol === 'https:';
const COOKIE_PREFIX = SECURE ? '__Secure-better-auth.' : 'better-auth.';
const SESSION_COOKIE = `${COOKIE_PREFIX}session_token`;
const PASSWORD = 'Conformance-Passw0rd!';
const NEW_PASSWORD = 'Conformance-Passw0rd!-changed';
const RUN = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
const email = (who) => `iamc-${who}-${RUN}@example.com`;
const fipsVectors = JSON.parse(readFileSync(join(here, 'vectors/fips-passwords.json'), 'utf8'));

// ---------------------------------------------------------------- results
class Skip extends Error {}
const results = [];
let lastExchange = null;
async function check(id, tag, description, fn) {
  if (!TAGS.has(tag)) {
    results.push({ id, tag, description, status: 'skip', reason: `tag ${tag} not selected` });
    return;
  }
  try {
    await fn();
    results.push({ id, tag, description, status: 'pass' });
    console.log(`PASS [${tag}] ${id} - ${description}`);
  } catch (error) {
    if (error instanceof Skip) {
      results.push({ id, tag, description, status: 'skip', reason: error.message });
      console.log(`SKIP [${tag}] ${id} - ${description} (${error.message})`);
      return;
    }
    results.push({ id, tag, description, status: 'fail', reason: error.message, exchange: lastExchange });
    console.log(`FAIL [${tag}] ${id} - ${description}\n     ${error.message}`);
    if (VERBOSE && lastExchange) console.log(JSON.stringify(lastExchange, null, 2));
  }
}
function need(value, what) {
  if (value === undefined || value === null || value === '') throw new Skip(`needs ${what}`);
  return value;
}
function expect(condition, message) {
  if (!condition) throw new Error(message);
}
function eq(actual, expected, what) {
  expect(
    JSON.stringify(actual) === JSON.stringify(expected),
    `${what}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`
  );
}
function status(res, code) {
  eq(res.status, code, `${res.method} ${res.path} status (body ${JSON.stringify(res.body)?.slice(0, 300)})`);
}
function errorBody(res, code, httpStatus) {
  status(res, httpStatus);
  expect(res.body && typeof res.body === 'object', `error body must be a JSON object, got ${JSON.stringify(res.body)}`);
  expect(typeof res.body.message === 'string' && res.body.message.length > 0, 'error body needs a message string');
  if (code !== null) eq(res.body.code, code, 'error code');
}
const isIsoDate = (v) => typeof v === 'string' && !Number.isNaN(Date.parse(v)) && /T.*Z$/.test(v);
const isId = (v) => typeof v === 'string' && v.length > 0;
const near = (iso, ms, slackMs) => Math.abs(Date.parse(iso) - (Date.now() + ms)) <= slackMs;

// ---------------------------------------------------------------- http + cookies
function parseSetCookie(line) {
  const [pair, ...rest] = line.split(';').map((part) => part.trim());
  const i = pair.indexOf('=');
  const attributes = {};
  for (const part of rest) {
    if (!part) continue;
    const j = part.indexOf('=');
    const key = (j < 0 ? part : part.slice(0, j)).toLowerCase();
    attributes[key] = j < 0 ? true : part.slice(j + 1);
  }
  return { name: pair.slice(0, i), value: pair.slice(i + 1), attributes, raw: line };
}
class Actor {
  constructor(label) {
    this.label = label;
    this.jar = new Map();
  }
  cookieHeader() {
    return [...this.jar].map(([k, v]) => `${k}=${v}`).join('; ');
  }
  async call(method, path, body, { headers = {}, origin = ORIGIN, cookie, query } = {}) {
    const url = new URL(BASE + path);
    for (const [k, v] of Object.entries(query ?? {})) url.searchParams.set(k, v);
    const h = { ...headers };
    if (origin !== null) h.origin = origin;
    const cookies = cookie ?? this.cookieHeader();
    if (cookies) h.cookie = cookies;
    if (body !== undefined) h['content-type'] = 'application/json';
    const res = await fetch(url, {
      method,
      headers: h,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: 'manual'
    });
    const setCookies = res.headers.getSetCookie().map(parseSetCookie);
    if (cookie === undefined) {
      for (const c of setCookies) {
        if (c.value === '' || c.attributes['max-age'] === '0') this.jar.delete(c.name);
        else this.jar.set(c.name, c.value);
      }
    }
    const text = await res.text();
    let parsed = text;
    try {
      parsed = text === '' ? '' : JSON.parse(text);
    } catch {
      /* keep text */
    }
    const out = { method, path, status: res.status, headers: res.headers, body: parsed, setCookies };
    lastExchange = {
      request: { method, url: url.href, headers: redactHeaders(h), body },
      response: { status: res.status, body: parsed, setCookie: setCookies.map((c) => c.raw) }
    };
    return out;
  }
  get(path, opts) {
    return this.call('GET', path, undefined, opts);
  }
  post(path, body = {}, opts) {
    return this.call('POST', path, body, opts);
  }
}
// The verbose dump of a failed exchange never prints credentials: it shows
// only the origin and content-type values and the names of the other request
// headers (cookies, the conformance hooks token, bearer tokens).
function redactHeaders(headers) {
  return {
    origin: headers.origin,
    'content-type': headers['content-type'],
    redacted: Object.keys(headers).filter((name) => name !== 'origin' && name !== 'content-type')
  };
}
function sessionCookieOf(res) {
  return res.setCookies.find((c) => c.name === SESSION_COOKIE);
}
function assertSessionCookie(cookie, { persistent }) {
  expect(cookie, `response must set ${SESSION_COOKIE}`);
  const a = cookie.attributes;
  eq(a.path, '/', 'session cookie Path');
  eq(a.httponly, true, 'session cookie HttpOnly');
  eq(String(a.samesite).toLowerCase(), 'lax', 'session cookie SameSite');
  eq(Boolean(a.secure), SECURE, 'session cookie Secure');
  expect(a.domain === undefined, 'session cookie must not set Domain by default');
  if (persistent) eq(a['max-age'], '86400', 'session cookie Max-Age');
  else expect(a['max-age'] === undefined && a.expires === undefined, 'remember-me=false session cookie must be a browser-session cookie');
}
function splitSigned(cookieValue) {
  const raw = decodeURIComponent(cookieValue);
  const dot = raw.lastIndexOf('.');
  return { raw, token: raw.slice(0, dot), signature: raw.slice(dot + 1) };
}

// ---------------------------------------------------------------- email (gateway mock)
async function mailbox(address) {
  const res = await fetch(`${EMAIL_MOCK}/__mock/email/messages?to=${encodeURIComponent(address)}`);
  if (!res.ok) throw new Error(`gateway mock answered ${res.status}`);
  return res.json();
}
async function nextMessage(address, before, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const messages = await mailbox(address);
    if (messages.length > before) return messages.at(-1);
    if (Date.now() > deadline) throw new Error(`no new email to ${address} within ${timeoutMs} ms`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}
function linkIn(message) {
  const body = `${message.text ?? ''}\n${message.html ?? ''}`;
  const match = body.match(new RegExp(`${BASE.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/[^\\s"'<>]+`));
  expect(match, `email must contain a link under ${BASE}: ${body.slice(0, 300)}`);
  return match[0];
}

// ---------------------------------------------------------------- test hooks
const hooks = {
  available: Boolean(HOOKS_TOKEN),
  async call(method, path, body) {
    const res = await new Actor('hooks').call(method, `/__conformance${path}`, body, {
      headers: { 'x-conformance-token': HOOKS_TOKEN }
    });
    if (res.status !== 200) throw new Error(`hook ${method} ${path} returned ${res.status} ${JSON.stringify(res.body)}`);
    return res.body;
  },
  async verifyEmail(address) {
    if (EMAIL_MOCK) {
      // The public path: ask for a verification email and follow its link.
      const before = (await mailbox(address)).length;
      status(await new Actor('verify-mail').post('/send-verification-email', { email: address }), 200);
      const message = await nextMessage(address, before);
      status(await new Actor('verify-link').get(linkIn(message).replace(BASE, '').replace(/&callbackURL=[^&]*/, '')), 200);
      return { status: true };
    }
    if (HOOKS_TOKEN) return this.call('POST', '/verify-email', { email: address });
    if (REFERENCE_PSQL) {
      // Reference Better Auth has no hooks; flip the column directly (baseline runs only).
      const [command, ...args] = REFERENCE_PSQL.split(/\s+/).filter(Boolean);
      execFileSync(command, [...args, '-v', 'ON_ERROR_STOP=1', '-q', '-v', `email=${address}`], {
        input: `update "user" set email_verified = true where email = :'email';\n`
      });
      return { status: true };
    }
    throw new Skip('needs IAM_CONFORMANCE_EMAIL_MOCK_URL, the verify-email hook (IAM_CONFORMANCE_HOOKS_TOKEN) or IAM_CONFORMANCE_REFERENCE_PSQL');
  },
  async seedUser(user) {
    if (!HOOKS_TOKEN) throw new Skip('needs the seed-user hook (IAM_CONFORMANCE_HOOKS_TOKEN)');
    return this.call('POST', '/seed-user', user);
  },
  async passwordHash(address) {
    if (!HOOKS_TOKEN) throw new Skip('needs the password-hash hook (IAM_CONFORMANCE_HOOKS_TOKEN)');
    return (await this.call('GET', `/password-hash?email=${encodeURIComponent(address)}`)).hash;
  },
  async rotateSigningKey() {
    if (!HOOKS_TOKEN) throw new Skip('needs the rotate-signing-key hook (IAM_CONFORMANCE_HOOKS_TOKEN)');
    return this.call('POST', '/rotate-signing-key', {});
  }
};
const CANONICAL_PBKDF2 = /^\$pbkdf2-sha256\$i=600000\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$/;

// A verified email takes effect for sessions created after the change; sign in
// again, as a user does after following a verification link.
async function verifyAndSignIn(actor, address) {
  const first = await actor.post('/sign-in/email', { email: address, password: PASSWORD });
  status(first, 200);
  if (first.body.user.emailVerified === true) return;
  await hooks.verifyEmail(address);
  status(await actor.post('/sign-in/email', { email: address, password: PASSWORD }), 200);
}

// ---------------------------------------------------------------- jwt helpers
async function fetchJwks() {
  const res = await new Actor('jwks').get('/jwks', { origin: null });
  status(res, 200);
  return res.body;
}
async function verifyJwt(token, jwks) {
  return jwtVerify(token, createLocalJWKSet(jwks ?? (await fetchJwks())), { issuer: ISSUER, audience: ISSUER });
}

// ================================================================ the flow
const owner = new Actor('owner');
const invitee = new Actor('invitee');
const outsider = new Actor('outsider');
const anon = new Actor('anon');
const state = {};

// ---- service basics
await check('ok', 'wire', 'GET /ok returns {ok:true}', async () => {
  const res = await anon.get('/ok');
  status(res, 200);
  eq(res.body, { ok: true }, 'body');
});
await check('cors.preflight', 'wire', 'CORS preflight from a trusted origin allows credentials', async () => {
  const res = await fetch(BASE + '/sign-in/email', {
    method: 'OPTIONS',
    headers: { origin: ORIGIN, 'access-control-request-method': 'POST', 'access-control-request-headers': 'content-type' }
  });
  expect(res.status === 204 || res.status === 200, `preflight status ${res.status}`);
  eq(res.headers.get('access-control-allow-origin'), ORIGIN, 'Access-Control-Allow-Origin');
  eq(res.headers.get('access-control-allow-credentials'), 'true', 'Access-Control-Allow-Credentials');
});
await check('session.anonymous', 'wire', 'GET /get-session without a cookie returns 200 null, no-store', async () => {
  const res = await anon.get('/get-session');
  status(res, 200);
  eq(res.body, null, 'body');
});
await check('token.anonymous', 'wire', 'GET /token without a session is 401 UNAUTHORIZED', async () => {
  errorBody(await anon.get('/token'), 'UNAUTHORIZED', 401);
});
await check('jwks.shape', 'wire', 'GET /jwks publishes public keys only, each with kid and alg', async () => {
  const res = await anon.get('/jwks', { origin: null });
  status(res, 200);
  expect(Array.isArray(res.body.keys), 'keys must be an array');
  for (const key of res.body.keys) {
    expect(isId(key.kid) && isId(key.alg) && isId(key.kty), `key needs kid, alg, kty: ${JSON.stringify(key)}`);
    for (const secret of ['d', 'p', 'q', 'dp', 'dq', 'qi', 'k'])
      expect(!(secret in key), `JWKS must not publish private member ${secret}`);
  }
});

// ---- sign-up
await check('signup.ok', 'wire', 'POST /sign-up/email creates the user, returns {token,user} and sets the session cookie', async () => {
  const res = await owner.post('/sign-up/email', {
    email: email('Owner').replace('Owner', 'OWNER'),
    password: PASSWORD,
    name: 'Ada Owner',
    firstName: 'Ada',
    lastName: 'Owner'
  });
  status(res, 200);
  const { token, user } = res.body;
  expect(/^[A-Za-z0-9]{32}$/.test(token), `token must be 32 alphanumerics, got ${token}`);
  eq(user.email, email('OWNER').toLowerCase(), 'user.email is stored lowercased');
  eq([user.name, user.firstName, user.lastName, user.emailVerified], ['Ada Owner', 'Ada', 'Owner', false], 'user fields');
  expect(isId(user.id) && isIsoDate(user.createdAt) && isIsoDate(user.updatedAt), 'user.id/createdAt/updatedAt');
  for (const hidden of ['password', 'passwordHash', 'hash'])
    expect(!(hidden in user), `user must not expose ${hidden}`);
  const cookie = sessionCookieOf(res);
  assertSessionCookie(cookie, { persistent: true });
  const signed = splitSigned(cookie.value);
  eq(signed.token, token, 'cookie value is <token>.<signature>');
  expect(/^[A-Za-z0-9+/]{43}=$/.test(signed.signature), `signature must be 44-char padded base64, got ${signed.signature}`);
  state.owner = { id: user.id, email: user.email, signupToken: token, signedCookie: cookie.value };
});
await check('signup.cookie-hmac', 'wire', 'session cookie signature is base64(HMAC-SHA256(secret, token)), URL-encoded', async () => {
  need(SECRET, 'IAM_CONFORMANCE_SECRET');
  const { signedCookie, signupToken } = need(state.owner, 'signup.ok');
  const expected = createHmac('sha256', SECRET).update(signupToken).digest('base64');
  eq(signedCookie, encodeURIComponent(`${signupToken}.${expected}`), 'cookie value');
});
await check('signup.duplicate', 'wire', 'duplicate email (any case) is 422 USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL', async () => {
  need(state.owner, 'signup.ok');
  const res = await anon.post('/sign-up/email', {
    email: email('owner').toUpperCase(),
    password: PASSWORD,
    name: 'x',
    firstName: 'x',
    lastName: 'x'
  });
  errorBody(res, 'USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL', 422);
  eq(res.setCookies.length, 0, 'no cookies on failure');
});
await check('signup.password-too-short', 'wire', 'password under 8 characters is 400 PASSWORD_TOO_SHORT', async () => {
  const res = await anon.post('/sign-up/email', { email: email('short'), password: 'short7!', name: 'x', firstName: 'x', lastName: 'x' });
  errorBody(res, 'PASSWORD_TOO_SHORT', 400);
});
await check('signup.password-too-long', 'wire', 'password over 128 characters is 400 PASSWORD_TOO_LONG', async () => {
  const res = await anon.post('/sign-up/email', { email: email('long'), password: 'a'.repeat(129), name: 'x', firstName: 'x', lastName: 'x' });
  errorBody(res, 'PASSWORD_TOO_LONG', 400);
});
await check('signup.invalid-email', 'wire', 'malformed email is 400 VALIDATION_ERROR', async () => {
  const res = await anon.post('/sign-up/email', { email: 'not-an-email', password: PASSWORD, name: 'x', firstName: 'x', lastName: 'x' });
  errorBody(res, 'VALIDATION_ERROR', 400);
});
await check('signup.missing-required-field', 'wire', 'missing required additional field (firstName) is 400 MISSING_FIELD', async () => {
  const res = await anon.post('/sign-up/email', { email: email('nofirst'), password: PASSWORD, name: 'x', lastName: 'x' });
  errorBody(res, 'MISSING_FIELD', 400);
});
await check('signup.untrusted-origin', 'wire', 'sign-up from an untrusted Origin is 403 INVALID_ORIGIN', async () => {
  const res = await anon.post(
    '/sign-up/email',
    { email: email('evil'), password: PASSWORD, name: 'x', firstName: 'x', lastName: 'x' },
    { origin: 'https://evil.example' }
  );
  errorBody(res, 'INVALID_ORIGIN', 403);
});
await check('signin.missing-origin', 'wire', 'sign-in with no Origin header is 403 MISSING_OR_NULL_ORIGIN', async () => {
  const res = await anon.post('/sign-in/email', { email: email('owner'), password: PASSWORD }, { origin: null });
  errorBody(res, 'MISSING_OR_NULL_ORIGIN', 403);
});

// ---- sign-in
await check('signin.ok', 'wire', 'POST /sign-in/email returns {redirect:false,token,user} and a fresh session cookie', async () => {
  need(state.owner, 'signup.ok');
  const res = await owner.post('/sign-in/email', { email: email('owner'), password: PASSWORD });
  status(res, 200);
  eq(res.body.redirect, false, 'redirect');
  expect(/^[A-Za-z0-9]{32}$/.test(res.body.token), 'token shape');
  expect(res.body.token !== state.owner.signupToken, 'sign-in creates a new session');
  eq(res.body.user.id, state.owner.id, 'user.id');
  eq([res.body.user.image, res.body.user.phoneNumber], [null, null], 'nullable user fields are present as null');
  assertSessionCookie(sessionCookieOf(res), { persistent: true });
  state.owner.token = res.body.token;
});
await check('signin.wrong-password', 'wire', 'wrong password is 401 INVALID_EMAIL_OR_PASSWORD, no cookie', async () => {
  const res = await anon.post('/sign-in/email', { email: email('owner'), password: 'Wrong-Passw0rd!' });
  errorBody(res, 'INVALID_EMAIL_OR_PASSWORD', 401);
  eq(res.setCookies.length, 0, 'no cookies on failure');
});
await check('signin.unknown-email', 'wire', 'unknown email gives the same 401 INVALID_EMAIL_OR_PASSWORD', async () => {
  errorBody(await anon.post('/sign-in/email', { email: email('nobody'), password: PASSWORD }), 'INVALID_EMAIL_OR_PASSWORD', 401);
});
await check('signin.email-case-insensitive', 'wire', 'sign-in matches the email case-insensitively', async () => {
  need(state.owner, 'signup.ok');
  status(await new Actor('case').post('/sign-in/email', { email: email('owner').toUpperCase(), password: PASSWORD }), 200);
});
await check('signin.untrusted-origin', 'wire', 'sign-in from an untrusted Origin is 403 INVALID_ORIGIN', async () => {
  errorBody(
    await anon.post('/sign-in/email', { email: email('owner'), password: PASSWORD }, { origin: 'https://evil.example' }),
    'INVALID_ORIGIN',
    403
  );
});
await check('signin.remember-me-false', 'wire', 'rememberMe:false sets a browser-session cookie plus signed dont_remember', async () => {
  need(state.owner, 'signup.ok');
  const res = await new Actor('transient').post('/sign-in/email', { email: email('owner'), password: PASSWORD, rememberMe: false });
  status(res, 200);
  assertSessionCookie(sessionCookieOf(res), { persistent: false });
  const dont = res.setCookies.find((c) => c.name === `${COOKIE_PREFIX}dont_remember`);
  expect(dont, 'dont_remember cookie must be set');
  eq(splitSigned(dont.value).token, 'true', 'dont_remember signed value');
  if (SECRET)
    eq(splitSigned(dont.value).signature, createHmac('sha256', SECRET).update('true').digest('base64'), 'dont_remember signature');
});

// ---- session
await check('session.read', 'wire', 'GET /get-session returns {session,user} with BA field names and 24h expiry', async () => {
  need(state.owner?.token, 'signin.ok');
  const res = await owner.get('/get-session');
  status(res, 200);
  expect(/no-store/.test(res.headers.get('cache-control') ?? ''), 'Cache-Control: no-store');
  const { session, user } = res.body;
  eq(session.token, state.owner.token, 'session.token');
  eq(session.userId, state.owner.id, 'session.userId');
  eq([session.activeOrganizationId, session.activeTeamId], [null, null], 'no active org/team yet');
  expect(isId(session.id), 'session.id');
  for (const k of ['expiresAt', 'createdAt', 'updatedAt']) expect(isIsoDate(session[k]), `session.${k} is an ISO date`);
  expect(near(session.expiresAt, 86400_000, 300_000), `session expires ~24h from now, got ${session.expiresAt}`);
  expect('ipAddress' in session && 'userAgent' in session, 'session.ipAddress and userAgent present');
  eq(user.id, state.owner.id, 'user.id');
  eq([user.firstName, user.lastName], ['Ada', 'Owner'], 'user additional fields');
  state.owner.sessionId = session.id;
});
await check('session.jwt-header', 'wire', 'get-session returns a JWT in set-auth-jwt and exposes the header to CORS', async () => {
  need(state.owner?.sessionId, 'session.read');
  const res = await owner.get('/get-session');
  const jwt = res.headers.get('set-auth-jwt');
  expect(jwt && jwt.split('.').length === 3, 'set-auth-jwt header carries a compact JWT');
  expect(/set-auth-jwt/i.test(res.headers.get('access-control-expose-headers') ?? ''), 'Access-Control-Expose-Headers includes set-auth-jwt');
  const { payload } = await verifyJwt(jwt);
  eq(payload.sessionId, state.owner.sessionId, 'sessionId claim');
});
await check('session.tampered-cookie', 'wire', 'a cookie with a bad signature reads as no session', async () => {
  need(state.owner?.token, 'signin.ok');
  const forged = encodeURIComponent(`${state.owner.token}.${'A'.repeat(43)}=`);
  const res = await anon.get('/get-session', { cookie: `${SESSION_COOKIE}=${forged}` });
  status(res, 200);
  eq(res.body, null, 'body');
});
await check('session.unsigned-cookie', 'wire', 'a bare token without a signature reads as no session', async () => {
  need(state.owner?.token, 'signin.ok');
  const res = await anon.get('/get-session', { cookie: `${SESSION_COOKIE}=${state.owner.token}` });
  status(res, 200);
  eq(res.body, null, 'body');
});
await check('session.list', 'wire', 'GET /list-sessions lists the caller\'s sessions', async () => {
  need(state.owner?.token, 'signin.ok');
  const res = await owner.get('/list-sessions');
  status(res, 200);
  expect(Array.isArray(res.body), 'array body');
  expect(res.body.some((s) => s.token === state.owner.token), 'current session listed');
  expect(res.body.every((s) => s.userId === state.owner.id), 'only the caller\'s sessions');
});
await check('user.update', 'wire', 'POST /update-user changes additional fields', async () => {
  need(state.owner?.token, 'signin.ok');
  const res = await owner.post('/update-user', { firstName: 'Augusta', lastName: 'Owner' });
  status(res, 200);
  const session = await owner.get('/get-session');
  eq(session.body.user.firstName, 'Augusta', 'firstName after update');
});

// ---- email verification and password reset (through the ForkLaunch email gateway)
const RESET_MESSAGE = 'If this email exists in our system, check your email for the reset link';
await check('email.disabled', 'wire', 'without an email gateway, send-verification-email and request-password-reset are disabled (400)', async () => {
  if (EMAIL_MOCK) throw new Skip('IAM_CONFORMANCE_EMAIL_MOCK_URL is set (gateway configured)');
  errorBody(await anon.post('/send-verification-email', { email: email('owner') }), 'VERIFICATION_EMAIL_NOT_ENABLED', 400);
  errorBody(await anon.post('/request-password-reset', { email: email('owner') }), 'RESET_PASSWORD_DISABLED', 400);
  errorBody(await anon.get('/verify-email', { query: { token: 'not-a-token' } }), 'INVALID_TOKEN', 401);
  errorBody(await anon.post('/reset-password', { newPassword: NEW_PASSWORD, token: 'x'.repeat(24) }), 'INVALID_TOKEN', 400);
});
await check('email.signup-sends-verification', 'wire', 'with the gateway, sign-up sends a verification email whose link carries an HS256 token', async () => {
  need(EMAIL_MOCK, 'IAM_CONFORMANCE_EMAIL_MOCK_URL');
  const who = new Actor('verifier');
  const res = await who.post('/sign-up/email', { email: email('verifier'), password: PASSWORD, name: 'Vera Fier', firstName: 'Vera', lastName: 'Fier' });
  status(res, 200);
  const message = await nextMessage(email('verifier'), 0);
  eq(message.to, [email('verifier')], 'recipient');
  eq(message.tags?.kind, 'email-verification', 'message tag kind');
  const link = new URL(linkIn(message));
  eq(link.pathname, `${BASE_PATH}/verify-email`, 'link path');
  eq(link.searchParams.get('callbackURL'), '/', 'default callbackURL');
  const token = link.searchParams.get('token');
  eq(decodeProtectedHeader(token), { alg: 'HS256' }, 'verification token header');
  const payload = JSON.parse(Buffer.from(token.split('.')[1], 'base64url').toString());
  eq([payload.email, payload.userId, payload.exp - payload.iat], [email('verifier'), res.body.user.id, 3600], 'token claims');
  if (SECRET) await jwtVerify(token, new TextEncoder().encode(SECRET), { algorithms: ['HS256'] });
  state.verifier = { actor: who, id: res.body.user.id };
});
await check('email.send-verification', 'wire', 'send-verification-email: {status:true} for anyone; session email must match; callbackURL is carried', async () => {
  need(EMAIL_MOCK, 'IAM_CONFORMANCE_EMAIL_MOCK_URL');
  const { actor } = need(state.verifier, 'email.signup-sends-verification');
  const unknown = await anon.post('/send-verification-email', { email: email('nobody') });
  eq([unknown.status, unknown.body], [200, { status: true }], 'unknown address answers the same');
  eq((await mailbox(email('nobody'))).length, 0, 'nothing is sent to an unknown address');
  errorBody(await actor.post('/send-verification-email', { email: email('someone-else') }), 'EMAIL_MISMATCH', 400);
  errorBody(await actor.post('/send-verification-email', { email: email('verifier'), callbackURL: 'https://evil.example/x' }), 'INVALID_CALLBACK_URL', 403);
  const before = (await mailbox(email('verifier'))).length;
  const res = await actor.post('/send-verification-email', { email: email('verifier'), callbackURL: `${ORIGIN}/verified` });
  eq([res.status, res.body], [200, { status: true }], 'body');
  const link = new URL(linkIn(await nextMessage(email('verifier'), before)));
  eq(link.searchParams.get('callbackURL'), `${ORIGIN}/verified`, 'callbackURL in link');
  state.verifier.link = link;
});
await check('email.verify', 'wire', 'verify-email: bad token is 401 or redirects with ?error; a good link verifies and redirects; repeat is idempotent', async () => {
  const { actor, link } = need(state.verifier?.link && state.verifier, 'email.send-verification');
  errorBody(await anon.get('/verify-email', { query: { token: 'not-a-token' } }), 'INVALID_TOKEN', 401);
  const bad = await anon.get('/verify-email', { query: { token: 'not-a-token', callbackURL: `${ORIGIN}/v` } });
  status(bad, 302);
  eq(bad.headers.get('location'), `${ORIGIN}/v?error=INVALID_TOKEN`, 'error redirect');
  errorBody(await anon.get('/verify-email', { query: { token: 'x', callbackURL: 'https://evil.example/v' } }), 'INVALID_CALLBACK_URL', 403);
  const good = await anon.get(link.pathname.slice(BASE_PATH.length) + link.search);
  status(good, 302);
  eq(good.headers.get('location'), `${ORIGIN}/verified`, 'redirect to callbackURL');
  const again = await anon.get('/verify-email', { query: { token: link.searchParams.get('token') } });
  eq([again.status, again.body], [200, { status: true, user: null }], 'already verified');
  eq((await actor.get('/get-session')).body.user.emailVerified, true, 'existing session sees emailVerified');
  errorBody(await actor.post('/send-verification-email', { email: email('verifier') }), 'EMAIL_ALREADY_VERIFIED', 400);
});
await check('email.password-reset', 'wire', 'request-password-reset mails a single-use 24-char token; the link redirects with ?token; reset-password sets the password', async () => {
  need(EMAIL_MOCK, 'IAM_CONFORMANCE_EMAIL_MOCK_URL');
  const { actor } = need(state.verifier, 'email.signup-sends-verification');
  const redirectTo = `${ORIGIN}/reset`;
  const unknown = await anon.post('/request-password-reset', { email: email('nobody'), redirectTo });
  eq([unknown.status, unknown.body], [200, { status: true, message: RESET_MESSAGE }], 'unknown address answers the same');
  errorBody(await anon.post('/request-password-reset', { email: email('verifier'), redirectTo: 'https://evil.example/r' }), 'INVALID_REDIRECT_URL', 403);
  const before = (await mailbox(email('verifier'))).length;
  const res = await anon.post('/request-password-reset', { email: email('verifier'), redirectTo });
  eq([res.status, res.body], [200, { status: true, message: RESET_MESSAGE }], 'body');
  const message = await nextMessage(email('verifier'), before);
  eq(message.tags?.kind, 'password-reset', 'message tag kind');
  const link = new URL(linkIn(message));
  const token = link.pathname.split('/').pop();
  expect(/^[A-Za-z0-9]{24}$/.test(token), `reset token is 24 alphanumerics, got ${token}`);
  eq(link.pathname, `${BASE_PATH}/reset-password/${token}`, 'link path');
  eq(link.searchParams.get('callbackURL'), redirectTo, 'callbackURL');
  const follow = await anon.get(`/reset-password/${token}`, { query: { callbackURL: redirectTo } });
  status(follow, 302);
  eq(follow.headers.get('location'), `${redirectTo}?token=${token}`, 'redirect with token');
  const bogus = await anon.get('/reset-password/bogusbogusbogus', { query: { callbackURL: redirectTo } });
  eq([bogus.status, bogus.headers.get('location')], [302, `${redirectTo}?error=INVALID_TOKEN`], 'bogus token redirect');
  errorBody(await anon.post('/reset-password', { newPassword: 'short', token }), 'PASSWORD_TOO_SHORT', 400);
  const done = await anon.post('/reset-password', { newPassword: NEW_PASSWORD, token });
  eq([done.status, done.body], [200, { status: true }], 'reset');
  errorBody(await anon.post('/reset-password', { newPassword: NEW_PASSWORD, token }), 'INVALID_TOKEN', 400);
  errorBody(await anon.post('/reset-password', { newPassword: NEW_PASSWORD }), 'INVALID_TOKEN', 400);
  errorBody(await anon.post('/sign-in/email', { email: email('verifier'), password: PASSWORD }), 'INVALID_EMAIL_OR_PASSWORD', 401);
  status(await new Actor('after-reset').post('/sign-in/email', { email: email('verifier'), password: NEW_PASSWORD }), 200);
  expect((await actor.get('/get-session')).body?.session, 'reset does not revoke existing sessions');
});

// ---- JWT
await check('token.issue', 'wire', 'GET /token returns {token}; JOSE verifies it against /jwks with BA claims', async () => {
  need(state.owner?.sessionId, 'session.read');
  const res = await owner.get('/token');
  status(res, 200);
  const header = decodeProtectedHeader(res.body.token);
  expect(isId(header.kid), 'JWT header has kid');
  const jwks = await fetchJwks();
  expect(jwks.keys.some((k) => k.kid === header.kid && k.alg === header.alg), 'signing key is published with the same alg');
  const { payload } = await verifyJwt(res.body.token, jwks);
  eq(payload.sub, state.owner.id, 'sub');
  eq(payload.sessionId, state.owner.sessionId, 'sessionId');
  eq(payload.email, state.owner.email, 'email');
  eq(payload.activeOrganizationId, null, 'activeOrganizationId before set-active');
  eq([payload.iss, payload.aud], [ISSUER, ISSUER], 'iss/aud');
  eq(payload.exp - payload.iat, 900, 'exp - iat');
  expect(Math.abs(payload.iat - Date.now() / 1000) < 120, 'iat is now');
  eq(
    Object.keys(payload).sort(),
    ['activeOrganizationId', 'aud', 'email', 'exp', 'iat', 'iss', 'sessionId', 'sub'],
    'claim set'
  );
  state.owner.jwt = res.body.token;
});
await check('token.tampered', 'wire', 'a JWT with a flipped signature bit fails JWKS verification', async () => {
  const jwt = need(state.owner?.jwt, 'token.issue');
  const [h, p, s] = jwt.split('.');
  const flipped = s[0] === 'A' ? 'B' + s.slice(1) : 'A' + s.slice(1);
  let failed = false;
  try {
    await verifyJwt(`${h}.${p}.${flipped}`);
  } catch {
    failed = true;
  }
  expect(failed, 'tampered token must not verify');
});
await check('fips.jwt.es384', 'fips', 'FIPS: JWTs are ES384 and every published key is EC P-384', async () => {
  if (!EXPECT_FIPS) throw new Skip('IAM_EXPECT_FIPS is not 1');
  const jwt = need(state.owner?.jwt, 'token.issue');
  eq(decodeProtectedHeader(jwt).alg, 'ES384', 'JWT alg');
  const current = (await fetchJwks()).keys.find((k) => k.kid === decodeProtectedHeader(jwt).kid);
  eq([current.kty, current.crv, current.alg], ['EC', 'P-384', 'ES384'], 'signing key');
});

// ---- organizations
const ORG_SLUG = `iamc-${RUN}`;
await check('org.create', 'wire', 'POST /organization/create makes the caller owner, with FL defaults', async () => {
  need(state.owner?.token, 'signin.ok');
  const res = await owner.post('/organization/create', { name: 'Conformance Org', slug: ORG_SLUG, domain: 'example.com' });
  status(res, 200);
  const org = res.body;
  eq([org.name, org.slug, org.domain, org.subscription, org.status], ['Conformance Org', ORG_SLUG, 'example.com', 'free', 'active'], 'org fields');
  expect(isId(org.id) && isIsoDate(org.createdAt), 'org.id/createdAt');
  eq(org.members?.length, 1, 'one member');
  eq([org.members[0].userId, org.members[0].role], [state.owner.id, 'owner'], 'creator is owner');
  state.org = org;
  const session = (await owner.get('/get-session')).body.session;
  eq(session.activeOrganizationId, org.id, 'create makes the new org active (keepCurrentActiveOrganization unset)');
  expect(isId(session.activeTeamId), 'create makes the default team active');
});
await check('org.create-duplicate-slug', 'wire', 'a taken slug is 400 ORGANIZATION_ALREADY_EXISTS', async () => {
  need(state.org, 'org.create');
  errorBody(await owner.post('/organization/create', { name: 'Again', slug: ORG_SLUG }), 'ORGANIZATION_ALREADY_EXISTS', 400);
});
await check('org.check-slug', 'wire', 'check-slug: taken is 400 ORGANIZATION_SLUG_ALREADY_TAKEN, free is {status:true}', async () => {
  need(state.org, 'org.create');
  errorBody(await owner.post('/organization/check-slug', { slug: ORG_SLUG }), 'ORGANIZATION_SLUG_ALREADY_TAKEN', 400);
  const free = await owner.post('/organization/check-slug', { slug: `${ORG_SLUG}-free` });
  status(free, 200);
  eq(free.body, { status: true }, 'body');
});
await check('org.list', 'wire', 'GET /organization/list returns the caller\'s organizations', async () => {
  need(state.org, 'org.create');
  const res = await owner.get('/organization/list');
  status(res, 200);
  expect(res.body.some((o) => o.id === state.org.id && o.slug === ORG_SLUG), 'created org listed');
  errorBody(await anon.get('/organization/list'), 'UNAUTHORIZED', 401);
});
await check('org.default-team', 'wire', 'with teams enabled, creating an org creates a team named after it', async () => {
  need(state.org, 'org.create');
  const res = await owner.get('/organization/list-teams', { query: { organizationId: state.org.id } });
  status(res, 200);
  expect(res.body.some((t) => t.name === 'Conformance Org' && t.organizationId === state.org.id), 'default team');
});
await check('org.set-active', 'wire', 'set-active updates the session and the JWT activeOrganizationId', async () => {
  need(state.org, 'org.create');
  const res = await owner.post('/organization/set-active', { organizationId: state.org.id });
  status(res, 200);
  eq(res.body.id, state.org.id, 'returns the organization');
  expect(!('members' in res.body), 'set-active returns the organization without members');
  const session = await owner.get('/get-session');
  eq(session.body.session.activeOrganizationId, state.org.id, 'session.activeOrganizationId');
  const { payload } = await verifyJwt((await owner.get('/token')).body.token);
  eq(payload.activeOrganizationId, state.org.id, 'JWT activeOrganizationId');
});
await check('org.set-active-not-member', 'wire', 'set-active on an org the caller is not in is 403 USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION', async () => {
  need(state.org, 'org.create');
  const res = await outsider.post('/sign-up/email', { email: email('outsider'), password: PASSWORD, name: 'Out Sider', firstName: 'Out', lastName: 'Sider' });
  status(res, 200);
  state.outsider = { id: res.body.user.id };
  errorBody(await outsider.post('/organization/set-active', { organizationId: state.org.id }), 'USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION', 403);
});
await check('org.update', 'wire', 'owner can update the active organization', async () => {
  need(state.org, 'org.create');
  const res = await owner.post('/organization/update', { data: { name: 'Conformance Org 2' } });
  status(res, 200);
  eq([res.body.id, res.body.name], [state.org.id, 'Conformance Org 2'], 'updated org');
});
await check('org.get-full', 'wire', 'get-full-organization returns members, invitations and teams', async () => {
  need(state.org, 'org.create');
  const res = await owner.get('/organization/get-full-organization');
  status(res, 200);
  eq(res.body.id, state.org.id, 'id');
  for (const k of ['members', 'invitations', 'teams']) expect(Array.isArray(res.body[k]), `${k} array`);
  const m = res.body.members.find((x) => x.userId === state.owner.id);
  eq([m.role, m.user?.email], ['owner', state.owner.email], 'owner member with user summary');
});
await check('org.active-member', 'wire', 'get-active-member and get-active-member-role report owner', async () => {
  need(state.org, 'org.create');
  const res = await owner.get('/organization/get-active-member');
  status(res, 200);
  eq([res.body.userId, res.body.organizationId, res.body.role], [state.owner.id, state.org.id, 'owner'], 'member');
  state.ownerMemberId = res.body.id;
  const role = await owner.get('/organization/get-active-member-role');
  status(role, 200);
  eq(role.body, { role: 'owner' }, 'role');
});
await check('org.has-permission', 'wire', 'has-permission: owner holds platform:write and member:update', async () => {
  need(state.org, 'org.create');
  const res = await owner.post('/organization/has-permission', { permissions: { platform: ['platform:write'], member: ['update'] } });
  status(res, 200);
  eq(res.body, { error: null, success: true }, 'body');
});

// ---- invitations
await check('invite.create', 'wire', 'owner invites by email; the invitation is pending for 48h', async () => {
  need(state.org, 'org.create');
  const res = await owner.post('/organization/invite-member', { email: email('INVITEE'), role: 'editor' });
  status(res, 200);
  const inv = res.body;
  eq([inv.email, inv.role, inv.status, inv.organizationId, inv.inviterId, inv.teamId], [email('invitee'), 'editor', 'pending', state.org.id, state.owner.id, null], 'invitation');
  expect(near(inv.expiresAt, 48 * 3600_000, 300_000), `expires in 48h, got ${inv.expiresAt}`);
  state.invitation = inv;
});
await check('invite.duplicate', 'wire', 're-inviting a pending email is 400 USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION', async () => {
  need(state.invitation, 'invite.create');
  errorBody(await owner.post('/organization/invite-member', { email: email('invitee'), role: 'editor' }), 'USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION', 400);
});
await check('invite.unknown-role', 'wire', 'inviting with an unknown role is 400', async () => {
  need(state.org, 'org.create');
  errorBody(await owner.post('/organization/invite-member', { email: email('norole'), role: 'no-such-role' }), null, 400);
});
await check('invite.list', 'wire', 'list-invitations shows the pending invitation', async () => {
  need(state.invitation, 'invite.create');
  const res = await owner.get('/organization/list-invitations');
  status(res, 200);
  expect(res.body.some((i) => i.id === state.invitation.id && i.status === 'pending'), 'listed');
});
await check('invite.unverified-recipient', 'wire', 'an unverified recipient cannot accept: 403 EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION', async () => {
  need(state.invitation, 'invite.create');
  const res = await invitee.post('/sign-up/email', { email: email('invitee'), password: PASSWORD, name: 'Ivy Invitee', firstName: 'Ivy', lastName: 'Invitee' });
  status(res, 200);
  state.invitee = { id: res.body.user.id, email: res.body.user.email };
  errorBody(
    await invitee.post('/organization/accept-invitation', { invitationId: state.invitation.id }),
    'EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION',
    403
  );
});
await check('invite.wrong-recipient', 'wire', 'another user cannot read or accept it: 403 YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION', async () => {
  need(state.invitation, 'invite.create');
  need(state.outsider, 'org.set-active-not-member');
  await verifyAndSignIn(outsider, email('outsider'));
  errorBody(await outsider.get('/organization/get-invitation', { query: { id: state.invitation.id } }), 'YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION', 403);
  errorBody(await outsider.post('/organization/accept-invitation', { invitationId: state.invitation.id }), 'YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION', 403);
});
await check('invite.recipient-reads', 'wire', 'a verified recipient sees it in list-user-invitations and get-invitation', async () => {
  need(state.invitee, 'invite.unverified-recipient');
  await verifyAndSignIn(invitee, email('invitee'));
  const list = await invitee.get('/organization/list-user-invitations');
  status(list, 200);
  const listed = list.body.find((i) => i.id === state.invitation.id);
  expect(listed, 'invitation listed for recipient');
  eq(listed.organizationName, 'Conformance Org 2', 'organizationName');
  const one = await invitee.get('/organization/get-invitation', { query: { id: state.invitation.id } });
  status(one, 200);
  eq([one.body.organizationSlug, one.body.inviterEmail, one.body.organizationName], [ORG_SLUG, state.owner.email, 'Conformance Org 2'], 'enriched invitation');
  state.inviteeVerified = true;
});
await check('invite.accept', 'wire', 'accept-invitation returns {invitation:accepted, member:editor}', async () => {
  need(state.inviteeVerified, 'invite.recipient-reads');
  const res = await invitee.post('/organization/accept-invitation', { invitationId: state.invitation.id });
  status(res, 200);
  eq(res.body.invitation.status, 'accepted', 'invitation.status');
  eq([res.body.member.userId, res.body.member.role, res.body.member.organizationId], [state.invitee.id, 'editor', state.org.id], 'member');
  state.inviteeMemberId = res.body.member.id;
  errorBody(await invitee.post('/organization/accept-invitation', { invitationId: state.invitation.id }), 'INVITATION_NOT_FOUND', 400);
  const orgs = await invitee.get('/organization/list');
  expect(orgs.body.some((o) => o.id === state.org.id), 'org now listed for the invitee');
});
await check('invite.reject', 'wire', 'reject-invitation returns {invitation:rejected, member:null}', async () => {
  need(state.org, 'org.create');
  need(state.outsider, 'org.set-active-not-member');
  const inv = await owner.post('/organization/invite-member', { email: email('outsider'), role: 'viewer' });
  status(inv, 200);
  await verifyAndSignIn(outsider, email('outsider'));
  const res = await outsider.post('/organization/reject-invitation', { invitationId: inv.body.id });
  status(res, 200);
  eq([res.body.invitation.status, res.body.member], ['rejected', null], 'body');
});
await check('invite.cancel', 'wire', 'cancel-invitation returns the invitation with status canceled', async () => {
  need(state.org, 'org.create');
  const inv = await owner.post('/organization/invite-member', { email: email('cancel'), role: 'viewer' });
  status(inv, 200);
  const res = await owner.post('/organization/cancel-invitation', { invitationId: inv.body.id });
  status(res, 200);
  eq([res.body.id, res.body.status], [inv.body.id, 'canceled'], 'body');
});

// ---- members
await check('member.list', 'wire', 'list-members returns {members,total} with user summaries', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  const res = await owner.get('/organization/list-members');
  status(res, 200);
  eq(res.body.total, 2, 'total');
  const m = res.body.members.find((x) => x.id === state.inviteeMemberId);
  eq([m.role, m.user.email, m.user.name], ['editor', state.invitee.email, 'Ivy Invitee'], 'member entry');
});
await check('member.non-admin-denied', 'wire', 'an editor cannot invite or change roles (403)', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  status(await invitee.post('/organization/set-active', { organizationId: state.org.id }), 200);
  errorBody(await invitee.post('/organization/invite-member', { email: email('x'), role: 'viewer' }), 'YOU_ARE_NOT_ALLOWED_TO_INVITE_USERS_TO_THIS_ORGANIZATION', 403);
  errorBody(await invitee.post('/organization/update-member-role', { memberId: state.ownerMemberId, role: 'viewer' }), 'YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER', 403);
  const perm = await invitee.post('/organization/has-permission', { permissions: { member: ['update'] } });
  eq(perm.body, { error: null, success: false }, 'editor lacks member:update');
  const role = await invitee.get('/organization/get-active-member-role');
  eq(role.body, { role: 'editor' }, 'editor role');
});
await check('member.update-role', 'wire', 'owner changes a member role; the response is the member', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  const res = await owner.post('/organization/update-member-role', { memberId: state.inviteeMemberId, role: 'admin' });
  status(res, 200);
  eq([res.body.id, res.body.role, res.body.userId], [state.inviteeMemberId, 'admin', state.invitee.id], 'member');
  const role = await invitee.get('/organization/get-active-member-role');
  eq(role.body, { role: 'admin' }, 'role after change');
});

// ---- teams
await check('team.lifecycle', 'wire', 'create, update, add member, list, set active, remove member, remove team', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  const created = await owner.post('/organization/create-team', { name: 'Team A' });
  status(created, 200);
  const team = created.body;
  eq([team.name, team.organizationId], ['Team A', state.org.id], 'team');
  expect(isId(team.id) && isIsoDate(team.createdAt) && isIsoDate(team.updatedAt), 'team ids/dates');
  const updated = await owner.post('/organization/update-team', { teamId: team.id, data: { name: 'Team B' } });
  status(updated, 200);
  eq(updated.body.name, 'Team B', 'renamed');
  const added = await owner.post('/organization/add-team-member', { teamId: team.id, userId: state.invitee.id });
  status(added, 200);
  eq([added.body.teamId, added.body.userId], [team.id, state.invitee.id], 'team member');
  const members = await invitee.get('/organization/list-team-members', { query: { teamId: team.id } });
  status(members, 200);
  expect(members.body.some((m) => m.userId === state.invitee.id), 'team member listed');
  errorBody(await owner.get('/organization/list-team-members', { query: { teamId: team.id } }), 'USER_IS_NOT_A_MEMBER_OF_THE_TEAM', 400);
  const mine = await invitee.get('/organization/list-user-teams');
  status(mine, 200);
  expect(mine.body.some((t) => t.id === team.id), 'list-user-teams');
  const active = await invitee.post('/organization/set-active-team', { teamId: team.id });
  status(active, 200);
  eq(active.body.id, team.id, 'set-active-team returns the team');
  eq((await invitee.get('/get-session')).body.session.activeTeamId, team.id, 'session.activeTeamId');
  const removedMember = await owner.post('/organization/remove-team-member', { teamId: team.id, userId: state.invitee.id });
  status(removedMember, 200);
  eq(typeof removedMember.body.message, 'string', 'message');
  const removed = await owner.post('/organization/remove-team', { teamId: team.id });
  status(removed, 200);
  eq(typeof removed.body.message, 'string', 'message');
  const left = await owner.get('/organization/list-teams');
  expect(!left.body.some((t) => t.id === team.id), 'team gone');
});

// ---- dynamic access control
await check('role.lifecycle', 'wire', 'dynamic roles: create, list, get, update, assign, check, delete', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  const created = await owner.post('/organization/create-role', { role: 'auditor', permission: { platform: ['platform:read'] } });
  status(created, 200);
  eq([created.body.success, created.body.roleData.role, created.body.roleData.organizationId], [true, 'auditor', state.org.id], 'created');
  eq(created.body.roleData.permission, { platform: ['platform:read'] }, 'permission is returned as an object');
  errorBody(await owner.post('/organization/create-role', { role: 'auditor', permission: { platform: ['platform:read'] } }), 'ROLE_NAME_IS_ALREADY_TAKEN', 400);
  errorBody(await owner.post('/organization/create-role', { role: 'owner', permission: { platform: ['platform:read'] } }), 'ROLE_NAME_IS_ALREADY_TAKEN', 400);
  errorBody(await owner.post('/organization/create-role', { role: 'bogus', permission: { nothing: ['x'] } }), 'INVALID_RESOURCE', 400);
  const list = await owner.get('/organization/list-roles');
  status(list, 200);
  expect(list.body.some((r) => r.role === 'auditor'), 'listed');
  const one = await owner.get('/organization/get-role', { query: { roleName: 'auditor' } });
  status(one, 200);
  eq(one.body.permission, { platform: ['platform:read'] }, 'get-role permission');
  const updated = await owner.post('/organization/update-role', { roleName: 'auditor', data: { permission: { platform: ['platform:read', 'platform:write'] } } });
  status(updated, 200);
  eq(updated.body.roleData.permission, { platform: ['platform:read', 'platform:write'] }, 'updated permission');
  status(await owner.post('/organization/update-member-role', { memberId: state.inviteeMemberId, role: 'auditor' }), 200);
  const perm = await invitee.post('/organization/has-permission', { permissions: { platform: ['platform:write'] } });
  eq(perm.body, { error: null, success: true }, 'custom role grants platform:write');
  errorBody(await owner.post('/organization/delete-role', { roleName: 'auditor' }), 'ROLE_IS_ASSIGNED_TO_MEMBERS', 400);
  status(await owner.post('/organization/update-member-role', { memberId: state.inviteeMemberId, role: 'viewer' }), 200);
  const deleted = await owner.post('/organization/delete-role', { roleName: 'auditor' });
  status(deleted, 200);
  eq(deleted.body, { success: true }, 'deleted');
});
await check('role.non-admin-denied', 'wire', 'a viewer cannot create roles: 403 YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  errorBody(await invitee.post('/organization/create-role', { role: 'sneaky', permission: { platform: ['platform:read'] } }), 'YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE', 403);
});
await check('member.leave-and-remove', 'wire', 'leave returns the member; removing a non-member is 400 MEMBER_NOT_FOUND', async () => {
  need(state.inviteeMemberId, 'invite.accept');
  const res = await invitee.post('/organization/leave', { organizationId: state.org.id });
  status(res, 200);
  eq([res.body.id, res.body.userId], [state.inviteeMemberId, state.invitee.id], 'left member');
  errorBody(await owner.post('/organization/remove-member', { memberIdOrEmail: email('outsider') }), 'MEMBER_NOT_FOUND', 400);
});

// ---- Google social sign-in (start only; no real Google)
await check('social.google-start', 'wire', 'sign-in/social google returns the Google authorize URL and a signed state cookie', async () => {
  need(GOOGLE_CLIENT_ID, 'IAM_GOOGLE_CLIENT_ID');
  const callbackURL = `${ORIGIN}/after-login`;
  const res = await anon.post('/sign-in/social', { provider: 'google', callbackURL });
  status(res, 200);
  eq(res.body.redirect, true, 'redirect');
  const url = new URL(res.body.url);
  eq(res.headers.get('location'), res.body.url, 'Location header mirrors url');
  eq(url.origin + url.pathname, 'https://accounts.google.com/o/oauth2/v2/auth', 'authorize endpoint');
  const q = Object.fromEntries(url.searchParams);
  eq(q.response_type, 'code', 'response_type');
  eq(q.client_id, GOOGLE_CLIENT_ID, 'client_id');
  eq(q.redirect_uri, `${BASE}/callback/google`, 'redirect_uri');
  eq(q.scope.split(' ').sort(), ['email', 'openid', 'profile'], 'scope');
  eq(q.code_challenge_method, 'S256', 'PKCE method');
  expect(/^[A-Za-z0-9_-]{43}$/.test(q.code_challenge), 'code_challenge is base64url SHA-256');
  expect(/^[A-Za-z0-9_-]{32}$/.test(q.state), `state is 32 base64url characters, got ${q.state}`);
  const stateCookie = res.setCookies.find((c) => c.name === `${COOKIE_PREFIX}state`);
  expect(stateCookie, 'state cookie set');
  eq(splitSigned(stateCookie.value).token, q.state, 'state cookie carries the state, signed');
  eq([stateCookie.attributes['max-age'], stateCookie.attributes.httponly, String(stateCookie.attributes.samesite).toLowerCase()], ['300', true, 'lax'], 'state cookie attributes');
  if (SECRET) eq(splitSigned(stateCookie.value).signature, createHmac('sha256', SECRET).update(q.state).digest('base64'), 'state cookie HMAC');
});
await check('social.untrusted-callback', 'wire', 'an untrusted callbackURL is 403 INVALID_CALLBACK_URL', async () => {
  need(GOOGLE_CLIENT_ID, 'IAM_GOOGLE_CLIENT_ID');
  errorBody(await anon.post('/sign-in/social', { provider: 'google', callbackURL: 'https://evil.example/x' }), 'INVALID_CALLBACK_URL', 403);
});
await check('social.unknown-provider', 'wire', 'an unconfigured provider is 404 PROVIDER_NOT_FOUND', async () => {
  errorBody(await anon.post('/sign-in/social', { provider: 'github' }), 'PROVIDER_NOT_FOUND', 404);
});
await check('social.callback-bad-state', 'wire', 'callback with an unknown state redirects to {base}/error?error=state_mismatch', async () => {
  need(GOOGLE_CLIENT_ID, 'IAM_GOOGLE_CLIENT_ID');
  const res = await anon.get('/callback/google', { query: { state: 'x'.repeat(32), code: 'bogus' } });
  status(res, 302);
  const location = new URL(res.headers.get('location'), BASE);
  eq(location.pathname, `${BASE_PATH}/error`, 'error path');
  eq(location.searchParams.get('error'), 'state_mismatch', 'error param');
});

// ---- password change
await check('password.change-wrong-current', 'wire', 'change-password with a wrong current password is 400 INVALID_PASSWORD', async () => {
  need(state.owner?.token, 'signin.ok');
  errorBody(await owner.post('/change-password', { currentPassword: 'Wrong-Passw0rd!', newPassword: NEW_PASSWORD }), 'INVALID_PASSWORD', 400);
  errorBody(await owner.post('/change-password', { currentPassword: PASSWORD, newPassword: 'short' }), 'PASSWORD_TOO_SHORT', 400);
});
await check('password.change', 'wire', 'change-password with revokeOtherSessions issues a new session and revokes the rest', async () => {
  need(state.owner?.token, 'signin.ok');
  const other = new Actor('owner-other-device');
  status(await other.post('/sign-in/email', { email: email('owner'), password: PASSWORD }), 200);
  const res = await owner.post('/change-password', { currentPassword: PASSWORD, newPassword: NEW_PASSWORD, revokeOtherSessions: true });
  status(res, 200);
  expect(/^[A-Za-z0-9]{32}$/.test(res.body.token) && res.body.token !== state.owner.token, 'new session token');
  eq(res.body.user.id, state.owner.id, 'user');
  assertSessionCookie(sessionCookieOf(res), { persistent: true });
  eq((await other.get('/get-session')).body, null, 'other device signed out');
  eq((await owner.get('/get-session')).body.session.token, res.body.token, 'caller keeps the new session');
  errorBody(await anon.post('/sign-in/email', { email: email('owner'), password: PASSWORD }), 'INVALID_EMAIL_OR_PASSWORD', 401);
  status(await new Actor('new-pw').post('/sign-in/email', { email: email('owner'), password: NEW_PASSWORD }), 200);
  state.owner.passwordChanged = true;
});
await check('session.revoke', 'wire', 'revoke-session, revoke-other-sessions and revoke-sessions return {status:true} and end sessions', async () => {
  need(state.invitee, 'invite.unverified-recipient');
  const [a, b, c] = [new Actor('dev-a'), new Actor('dev-b'), new Actor('dev-c')];
  for (const d of [a, b, c]) status(await d.post('/sign-in/email', { email: email('invitee'), password: PASSWORD }), 200);
  const bToken = (await b.get('/get-session')).body.session.token;
  const revoked = await a.post('/revoke-session', { token: bToken });
  status(revoked, 200);
  eq(revoked.body, { status: true }, 'revoke-session body');
  eq((await b.get('/get-session')).body, null, 'revoked session is gone');
  const unknown = await a.post('/revoke-session', { token: 'x'.repeat(32) });
  eq([unknown.status, unknown.body], [200, { status: true }], 'unknown token still answers {status:true}');
  const others = await a.post('/revoke-other-sessions', {});
  eq([others.status, others.body], [200, { status: true }], 'revoke-other-sessions');
  eq((await c.get('/get-session')).body, null, 'other session gone');
  expect((await a.get('/get-session')).body?.session, 'caller session kept');
  const all = await a.post('/revoke-sessions', {});
  eq([all.status, all.body], [200, { status: true }], 'revoke-sessions');
  eq((await a.get('/get-session')).body, null, 'caller session gone too');
  errorBody(await anon.post('/revoke-sessions', {}), 'UNAUTHORIZED', 401);
});
await check('session.post-get-session', 'wire', 'POST /get-session is 405 METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED', async () => {
  errorBody(await anon.post('/get-session', {}), 'METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED', 405);
});
await check('fips.password.new-hash-format', 'fips', 'FIPS: new and changed passwords are stored in the canonical PBKDF2 format', async () => {
  if (!EXPECT_FIPS) throw new Skip('IAM_EXPECT_FIPS is not 1');
  need(state.owner?.passwordChanged, 'password.change');
  const hash = await hooks.passwordHash(email('owner'));
  expect(CANONICAL_PBKDF2.test(hash), `hash must match ${CANONICAL_PBKDF2}, got ${hash}`);
  const invitee = await hooks.passwordHash(email('invitee'));
  expect(CANONICAL_PBKDF2.test(invitee), 'sign-up hash is canonical too');
});

// ---- legacy password import and rehash (test hooks)
for (const vector of fipsVectors.vectors) {
  await check(`fips.password.${vector.format}`, 'fips', `FIPS: a seeded ${vector.format} hash signs in${vector.rehashOnSignIn ? ' and is rehashed to canonical PBKDF2' : ' and is kept'}`, async () => {
    const who = email(`seed-${vector.format}`);
    await hooks.seedUser({ email: who, name: 'Seed User', firstName: 'Seed', lastName: 'User', emailVerified: true, passwordHash: vector.hash });
    errorBody(await anon.post('/sign-in/email', { email: who, password: fipsVectors.wrongPassword }), 'INVALID_EMAIL_OR_PASSWORD', 401);
    eq(await hooks.passwordHash(who), vector.hash, 'a failed sign-in leaves the stored hash alone');
    const res = await new Actor('seed').post('/sign-in/email', { email: who, password: fipsVectors.password });
    status(res, 200);
    const after = await hooks.passwordHash(who);
    if (vector.rehashOnSignIn) {
      if (EXPECT_FIPS) expect(CANONICAL_PBKDF2.test(after), `rehashed to canonical, got ${after}`);
      expect(after !== vector.hash, 'hash replaced');
    } else eq(after, vector.hash, 'canonical hash kept');
    status(await new Actor('seed-again').post('/sign-in/email', { email: who, password: fipsVectors.password }), 200);
  });
}

// ---- signing key rotation (test hook)
await check('fips.jwks.rotation', 'fips', 'after rotation JWKS publishes current and previous keys; old tokens still verify', async () => {
  const oldJwt = need(state.owner?.jwt, 'token.issue');
  const rotated = await hooks.rotateSigningKey();
  const jwks = await fetchJwks();
  const oldKid = decodeProtectedHeader(oldJwt).kid;
  expect(jwks.keys.some((k) => k.kid === oldKid), 'previous key still published');
  expect(jwks.keys.some((k) => k.kid === rotated.kid), 'new key published');
  await verifyJwt(oldJwt, jwks);
  const fresh = await owner.get('/token');
  status(fresh, 200);
  eq(decodeProtectedHeader(fresh.body.token).kid, rotated.kid, 'new tokens use the new key');
  if (EXPECT_FIPS) expect(jwks.keys.every((k) => k.alg === 'ES384'), 'all published keys are ES384 in FIPS mode');
});

// ---- sign-out (last: it ends the owner's session)
await check('signout', 'wire', 'sign-out returns {success:true}, clears session_token, session_data and dont_remember', async () => {
  need(state.owner?.token, 'signin.ok');
  const before = owner.cookieHeader();
  const res = await owner.post('/sign-out', {});
  status(res, 200);
  eq(res.body, { success: true }, 'body');
  for (const name of ['session_token', 'session_data', 'dont_remember']) {
    const c = res.setCookies.find((x) => x.name === `${COOKIE_PREFIX}${name}`);
    expect(c, `clears ${COOKIE_PREFIX}${name}`);
    eq([c.value, c.attributes['max-age'], c.attributes.path], ['', '0', '/'], `${name} cleared`);
  }
  const replay = await anon.get('/get-session', { cookie: before });
  eq(replay.body, null, 'replaying the old cookie finds no session');
  errorBody(await anon.get('/token', { cookie: before }), 'UNAUTHORIZED', 401);
});
await check('fips.hooks.guarded', 'fips', 'test hooks reject a request without the conformance token', async () => {
  need(HOOKS_TOKEN, 'IAM_CONFORMANCE_HOOKS_TOKEN');
  const res = await anon.post('/__conformance/verify-email', { email: email('owner') });
  expect(res.status === 401 || res.status === 404, `expected 401 or 404, got ${res.status}`);
});

// ---------------------------------------------------------------- summary
const count = (s, tag) => results.filter((r) => r.status === s && (!tag || r.tag === tag)).length;
const summary = {
  service: BASE,
  tags: [...TAGS],
  expectFips: EXPECT_FIPS,
  wire: { pass: count('pass', 'wire'), fail: count('fail', 'wire'), skip: count('skip', 'wire') },
  fips: { pass: count('pass', 'fips'), fail: count('fail', 'fips'), skip: count('skip', 'fips') }
};
console.log(
  `\nwire: ${summary.wire.pass} pass, ${summary.wire.fail} fail, ${summary.wire.skip} skip | ` +
    `fips: ${summary.fips.pass} pass, ${summary.fips.fail} fail, ${summary.fips.skip} skip`
);
if (env.IAM_CONFORMANCE_REPORT)
  writeFileSync(env.IAM_CONFORMANCE_REPORT, JSON.stringify({ summary, results }, null, 2) + '\n');
process.exit(count('fail') === 0 ? 0 : 1);
