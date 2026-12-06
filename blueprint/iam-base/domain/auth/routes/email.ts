// Email verification and password reset through the ForkLaunch email gateway
// (plan/IAM-BASE-FIPS-AUTH.md section 9.9). Ported from Better Auth (MIT),
// better-auth/src/api/routes/email-verification.ts and password.ts (1.7.29).
import type { AuthContext } from '../context';
import {
  RESET_REQUEST_MESSAGE,
  RESET_TOKEN_EXPIRES_IN_SECONDS,
  SEND_VERIFICATION_FLOOR_MS,
  VERIFICATION_TOKEN_EXPIRES_IN_SECONDS
} from '../constants';
import { signHs256, verifyHs256 } from '../crypto/jwt';
import { hashPassword } from '../crypto/passwords';
import { resetToken } from '../crypto/random';
import { AuthError, badRequest, err, forbidden } from '../errors';
import type { UserRow } from '../store';
import { emailField, optStr, str } from '../wire';
import { isTrustedOrigin } from '../config';
import { assertPasswordLength } from './core';

const appendQuery = (url: string, params: Record<string, string>) => {
  const query = new URLSearchParams(params).toString();
  const hashAt = url.indexOf('#');
  const base = hashAt >= 0 ? url.slice(0, hashAt) : url;
  const hash = hashAt >= 0 ? url.slice(hashAt) : '';
  return `${base}${base.includes('?') ? '&' : '?'}${query}${hash}`;
};

/** Sends the verification email (throws when the gateway refuses: a 500). */
export async function sendVerificationEmail(
  c: AuthContext,
  user: Pick<UserRow, 'id' | 'email'>,
  callbackURL: string | undefined
) {
  if (!c.deps.email) throw badRequest('VERIFICATION_EMAIL_NOT_ENABLED');
  const iat = Math.floor(Date.now() / 1000);
  const token = signHs256(
    {
      email: user.email.toLowerCase(),
      userId: user.id,
      iat,
      exp: iat + VERIFICATION_TOKEN_EXPIRES_IN_SECONDS
    },
    c.config.secret
  );
  const url = `${c.config.authBaseURL}/verify-email?token=${token}&callbackURL=${encodeURIComponent(callbackURL || '/')}`;
  await c.deps.email.sendVerification(user.email, url);
}

export async function sendVerificationEmailRoute(c: AuthContext) {
  if (!c.deps.email) throw badRequest('VERIFICATION_EMAIL_NOT_ENABLED');
  const email = emailField(c.req.body);
  const callbackURL = optStr(c.req.body, 'callbackURL');
  const current = await c.session();
  if (!current) {
    // Constant-time floor: the response must not reveal whether the address
    // exists or is already verified.
    const start = Date.now();
    let failure: unknown;
    const user = await c.store.findUserByEmail(email);
    if (user && !user.emailVerified) {
      try {
        await sendVerificationEmail(c, user, callbackURL);
      } catch (error) {
        failure = error;
      }
    }
    const remaining = SEND_VERIFICATION_FLOOR_MS - (Date.now() - start);
    if (remaining > 0) await new Promise((r) => setTimeout(r, remaining));
    if (failure) throw failure;
    return { status: true };
  }
  if (current.user.email.toLowerCase() !== email)
    throw badRequest('EMAIL_MISMATCH');
  if (current.user.emailVerified) throw badRequest('EMAIL_ALREADY_VERIFIED');
  await sendVerificationEmail(c, current.user, callbackURL);
  return { status: true };
}

export async function verifyEmail(c: AuthContext) {
  const token = c.req.query.token;
  const callbackURL = c.req.query.callbackURL;
  if (
    callbackURL &&
    !isTrustedOrigin(c.config, callbackURL, { allowRelativePaths: true })
  )
    throw forbidden('INVALID_CALLBACK_URL');
  if (token === undefined)
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[query.token] Invalid input: expected string, received undefined'
    );
  const fail = (code: 'INVALID_TOKEN' | 'TOKEN_EXPIRED' | 'USER_NOT_FOUND') => {
    if (callbackURL) {
      c.res.redirect(appendQuery(callbackURL, { error: code }));
      return undefined;
    }
    throw err(401, code);
  };
  const result = verifyHs256(token, c.config.secret);
  if (!result.ok)
    return fail(
      result.reason === 'expired' ? 'TOKEN_EXPIRED' : 'INVALID_TOKEN'
    );
  const { email, userId, updateTo } = result.payload;
  if (typeof email !== 'string' || updateTo !== undefined)
    return fail('INVALID_TOKEN');
  const user = await c.store.findUserByEmail(email);
  if (!user) return fail('USER_NOT_FOUND');
  if (userId !== undefined && userId !== user.id) return fail('INVALID_TOKEN');
  if (!user.emailVerified) await c.store.markEmailVerified(user.email);
  if (callbackURL) {
    c.res.redirect(callbackURL);
    return undefined;
  }
  return { status: true, user: null };
}

export async function requestPasswordReset(c: AuthContext) {
  if (!c.deps.email) throw badRequest('RESET_PASSWORD_DISABLED');
  const email = emailField(c.req.body);
  const redirectTo = optStr(c.req.body, 'redirectTo');
  const user = await c.store.findUserByEmail(email);
  if (user) {
    const token = resetToken();
    await c.store.createResetToken(
      token,
      user.id,
      new Date(Date.now() + RESET_TOKEN_EXPIRES_IN_SECONDS * 1000)
    );
    const url = `${c.config.authBaseURL}/reset-password/${token}?callbackURL=${encodeURIComponent(redirectTo ?? '')}`;
    await c.deps.email.sendPasswordReset(user.email, url);
  }
  return { status: true, message: RESET_REQUEST_MESSAGE };
}

export async function resetPasswordCallback(c: AuthContext, token: string) {
  const callbackURL = c.req.query.callbackURL;
  if (!callbackURL)
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[query.callbackURL] Invalid input: expected string, received undefined'
    );
  if (!isTrustedOrigin(c.config, callbackURL, { allowRelativePaths: true }))
    throw forbidden('INVALID_CALLBACK_URL');
  const live = token ? await c.store.findLiveResetToken(token) : null;
  c.res.redirect(
    appendQuery(callbackURL, live ? { token } : { error: 'INVALID_TOKEN' })
  );
  return undefined;
}

export async function resetPassword(c: AuthContext) {
  const body = c.req.body;
  const token = optStr(body, 'token') ?? c.req.query.token;
  if (!token) throw badRequest('INVALID_TOKEN');
  const newPassword = str(body, 'newPassword');
  assertPasswordLength(newPassword);
  const consumed = await c.store.consumeResetToken(token);
  if (!consumed) throw badRequest('INVALID_TOKEN');
  const user = await c.store.findUserById(consumed.userId);
  if (!user) throw badRequest('USER_NOT_FOUND');
  await c.store.setPasswordHash(user.id, await hashPassword(newPassword));
  return { status: true };
}
