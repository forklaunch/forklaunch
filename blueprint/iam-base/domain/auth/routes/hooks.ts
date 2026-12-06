// Test-only conformance hooks (plan/IAM-BASE-FIPS-AUTH.md section 14).
// Mounted only when IAM_CONFORMANCE_HOOKS_TOKEN is set outside production
// (resolveAuthConfig refuses to start with the token set in production).
import { timingSafeEqual } from 'node:crypto';
import type { AuthContext } from '../context';
import { err } from '../errors';
import { emailField, optBool, str } from '../wire';

function assertToken(c: AuthContext) {
  const expected = Buffer.from(c.config.hooksToken ?? '', 'utf8');
  const given = Buffer.from(c.req.headers['x-conformance-token'] ?? '', 'utf8');
  if (
    expected.length === 0 ||
    given.length !== expected.length ||
    !timingSafeEqual(given, expected)
  )
    throw err(401, 'UNAUTHORIZED');
}

export async function hookVerifyEmail(c: AuthContext) {
  assertToken(c);
  await c.store.markEmailVerified(emailField(c.req.body));
  return { status: true };
}

export async function hookSeedUser(c: AuthContext) {
  assertToken(c);
  const body = c.req.body;
  const user = await c.store.createUser({
    email: emailField(body),
    name: str(body, 'name'),
    firstName: str(body, 'firstName'),
    lastName: str(body, 'lastName'),
    emailVerified: optBool(body, 'emailVerified') ?? false
  });
  // Stored verbatim, in whatever format it arrives (section 7 formats).
  await c.store.setPasswordHash(user.id, str(body, 'passwordHash'));
  return { userId: user.id };
}

export async function hookPasswordHash(c: AuthContext) {
  assertToken(c);
  const user = await c.store.findUserByEmail(c.req.query.email ?? '');
  const hash = user ? await c.store.findPasswordHash(user.id) : null;
  if (!hash) throw err(404, 'USER_NOT_FOUND');
  return { hash };
}

export async function hookRotateSigningKey(c: AuthContext) {
  assertToken(c);
  return { kid: await c.deps.keys.rotate(c.store) };
}
