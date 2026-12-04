// Core Better Auth routes (plan/IAM-BASE-FIPS-AUTH.md sections 9.1 and 9.2).
// Behavior ported from Better Auth (MIT), better-auth/src/api/routes/
// sign-up.ts, sign-in.ts, session.ts, sign-out.ts, update-user.ts and
// plugins/jwt/index.ts (1.7.29).
import type { AuthContext } from '../context';
import {
  JWT_EXPIRES_IN_SECONDS,
  SESSION_EXPIRES_IN_SECONDS,
  SESSION_FRESH_AGE_SECONDS
} from '../constants';
import {
  hashPassword,
  PASSWORD_MAX_LENGTH,
  PASSWORD_MIN_LENGTH,
  verifyPassword
} from '../crypto/passwords';
import { sessionToken } from '../crypto/random';
import { AuthError, badRequest, err, forbidden } from '../errors';
import type { SessionRow, UserRow } from '../store';
import {
  emailField,
  missingField,
  optBool,
  optStr,
  sessionJson,
  str,
  userJson
} from '../wire';
import { sendVerificationEmail } from './email';

export function assertPasswordLength(password: string) {
  if (password.length < PASSWORD_MIN_LENGTH)
    throw badRequest('PASSWORD_TOO_SHORT');
  if (password.length > PASSWORD_MAX_LENGTH)
    throw badRequest('PASSWORD_TOO_LONG');
}

export async function createSessionFor(
  c: AuthContext,
  userId: string,
  { rememberMe = true } = {}
): Promise<SessionRow> {
  const xff = c.req.headers['x-forwarded-for'];
  const session = await c.store.createSession({
    token: sessionToken(),
    userId,
    expiresAt: new Date(Date.now() + SESSION_EXPIRES_IN_SECONDS * 1000),
    ipAddress: xff ? xff.split(',')[0].trim() : c.req.ip,
    userAgent: c.req.headers['user-agent'] ?? null,
    dontRemember: !rememberMe
  });
  c.setSessionCookie(session.token, !rememberMe);
  return session;
}

export async function issueJwt(
  c: AuthContext,
  session: SessionRow,
  user: UserRow
): Promise<string> {
  const iat = Math.floor(Date.now() / 1000);
  return c.deps.keys.sign(c.store, {
    sub: user.id,
    sessionId: session.id,
    email: user.email,
    activeOrganizationId: session.activeOrganizationId ?? null,
    iat,
    exp: iat + JWT_EXPIRES_IN_SECONDS,
    iss: c.config.issuer,
    aud: c.config.issuer
  });
}

export const ok = async () => ({ ok: true });

export async function signUpEmail(c: AuthContext) {
  const body = c.req.body;
  const name = str(body, 'name');
  const email = emailField(body);
  const password = str(body, 'password');
  const image = optStr(body, 'image');
  const callbackURL = optStr(body, 'callbackURL');
  const rememberMe = optBool(body, 'rememberMe') ?? true;
  if (!password) throw badRequest('INVALID_PASSWORD');
  assertPasswordLength(password);
  const firstName = body.firstName;
  const lastName = body.lastName;
  const phoneNumber = body.phoneNumber;
  if (firstName === undefined || firstName === null)
    throw missingField('firstName');
  if (lastName === undefined || lastName === null)
    throw missingField('lastName');
  if (typeof firstName !== 'string' || typeof lastName !== 'string')
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[body.firstName] Invalid input'
    );
  if (
    phoneNumber !== undefined &&
    phoneNumber !== null &&
    typeof phoneNumber !== 'string'
  )
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[body.phoneNumber] Invalid input'
    );

  if (await c.store.findUserByEmail(email))
    throw err(422, 'USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL');

  const passwordHash = await hashPassword(password);
  let user: UserRow;
  try {
    user = await c.store.createUser({
      email,
      name,
      firstName,
      lastName,
      image: image ?? null,
      phoneNumber: (phoneNumber as string | undefined) ?? null
    });
  } catch (error) {
    // A concurrent sign-up with the same email lost the unique race.
    if (await c.store.findUserByEmail(email))
      throw err(422, 'USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL');
    throw error;
  }
  await c.store.setPasswordHash(user.id, passwordHash);

  if (c.deps.email) await sendVerificationEmail(c, user, callbackURL);

  const session = await createSessionFor(c, user.id, { rememberMe });
  return { token: session.token, user: userJson(user, { omitNull: true }) };
}

export async function signInEmail(c: AuthContext) {
  const body = c.req.body;
  const email = emailField(body);
  const password = str(body, 'password');
  const callbackURL = optStr(body, 'callbackURL');
  const rememberMe = optBool(body, 'rememberMe') ?? true;

  const user = await c.store.findUserByEmail(email);
  const storedHash = user ? await c.store.findPasswordHash(user.id) : null;
  if (!user || !storedHash) {
    // Same cost as a real check, so response time does not reveal the email.
    await hashPassword(password);
    throw err(401, 'INVALID_EMAIL_OR_PASSWORD');
  }
  const result = await verifyPassword(storedHash, password);
  if (!result.valid) throw err(401, 'INVALID_EMAIL_OR_PASSWORD');
  if (result.needsRehash)
    await c.store.setPasswordHash(user.id, await hashPassword(password));

  const session = await createSessionFor(c, user.id, { rememberMe });
  return {
    redirect: Boolean(callbackURL),
    token: session.token,
    ...(callbackURL ? { url: callbackURL } : {}),
    user: userJson(user)
  };
}

export async function getSession(c: AuthContext) {
  c.res.headers.set('cache-control', 'no-store');
  c.res.headers.set('pragma', 'no-cache');
  const current = await c.session({ refresh: true });
  if (!current) return null;
  c.res.headers.set(
    'set-auth-jwt',
    await issueJwt(c, current.session, current.user)
  );
  c.res.headers.set('access-control-expose-headers', 'set-auth-jwt');
  return {
    session: sessionJson(current.session),
    user: userJson(current.user)
  };
}

export async function postGetSession(): Promise<never> {
  throw err(405, 'METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED');
}

export async function signOut(c: AuthContext) {
  const token = c.signedCookie('session_token');
  if (token) await c.store.deleteSessionByToken(token);
  for (const name of ['session_token', 'session_data', 'dont_remember'])
    c.clearCookie(name);
  return { success: true };
}

export async function updateUser(c: AuthContext) {
  const { user } = await c.requireSession();
  const body = c.req.body;
  if (body.email !== undefined) throw badRequest('EMAIL_CAN_NOT_BE_UPDATED');
  const patch: Partial<UserRow> = {};
  for (const field of ['name', 'firstName', 'lastName'] as const) {
    const value = optStr(body, field);
    if (value !== undefined) patch[field] = value;
  }
  for (const field of ['image', 'phoneNumber'] as const) {
    if (body[field] === null) patch[field] = null;
    else {
      const value = optStr(body, field);
      if (value !== undefined) patch[field] = value;
    }
  }
  if (Object.keys(patch).length) await c.store.updateUser(user.id, patch);
  return { status: true };
}

export async function changePassword(c: AuthContext) {
  const { user } = await c.requireSession();
  const body = c.req.body;
  const currentPassword = str(body, 'currentPassword');
  const newPassword = str(body, 'newPassword');
  const revokeOtherSessions = optBool(body, 'revokeOtherSessions') ?? false;
  assertPasswordLength(newPassword);
  const storedHash = await c.store.findPasswordHash(user.id);
  if (!storedHash) throw badRequest('CREDENTIAL_ACCOUNT_NOT_FOUND');
  if (!(await verifyPassword(storedHash, currentPassword)).valid)
    throw badRequest('INVALID_PASSWORD');
  await c.store.setPasswordHash(user.id, await hashPassword(newPassword));
  let token: string | null = null;
  if (revokeOtherSessions) {
    await c.store.deleteUserSessions(user.id);
    const next = await createSessionFor(c, user.id);
    token = next.token;
    c.resetSession({ session: next, user });
  }
  const fresh = (await c.store.findUserById(user.id)) ?? user;
  return { token, user: userJson(fresh) };
}

export async function listSessions(c: AuthContext) {
  const { session, user } = await c.requireSession();
  if (
    session.createdAt.getTime() <
    Date.now() - SESSION_FRESH_AGE_SECONDS * 1000
  )
    throw forbidden('SESSION_NOT_FRESH');
  return (await c.store.listSessions(user.id)).map(sessionJson);
}

export async function revokeSession(c: AuthContext) {
  const { user } = await c.requireSession();
  const token = str(c.req.body, 'token');
  await c.store.deleteSessionByToken(token, user.id);
  return { status: true };
}

export async function revokeSessions(c: AuthContext) {
  const { user } = await c.requireSession();
  await c.store.deleteUserSessions(user.id);
  return { status: true };
}

export async function revokeOtherSessions(c: AuthContext) {
  const { user, session } = await c.requireSession();
  await c.store.deleteUserSessions(user.id, session.id);
  return { status: true };
}

const escapeHtml = (value: string) =>
  value.replace(
    /[&<>"']/g,
    (ch) =>
      ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[
        ch
      ] as string
  );

export async function errorPage(c: AuthContext) {
  const code = c.req.query.error ?? 'UNKNOWN';
  const description = c.req.query.error_description ?? '';
  c.res.raw = {
    contentType: 'text/html; charset=utf-8',
    body: `<!DOCTYPE html><html><head><meta charset="utf-8"><title>Sign-in error</title></head><body><h1>Something went wrong</h1><p>Error code: <code>${escapeHtml(code)}</code></p>${description ? `<p>${escapeHtml(description)}</p>` : ''}</body></html>`
  };
  return undefined;
}

export async function token(c: AuthContext) {
  const { session, user } = await c.requireSession();
  return { token: await issueJwt(c, session, user) };
}

export async function jwks(c: AuthContext) {
  return c.deps.keys.jwks(c.store);
}
