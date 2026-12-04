// Google sign-in (plan/IAM-BASE-FIPS-AUTH.md section 9.3). Ported from
// Better Auth (MIT), better-auth/src/api/routes/sign-in.ts (signInSocial),
// callback.ts, oauth2/state.ts and @better-auth/core social-providers/google.ts
// (1.7.29). Google ID tokens are verified with node:crypto (RS256/ES256).
type JsonWebKey = Record<string, unknown> & {
  kid?: string;
  kty?: string;
  crv?: string;
};
import type { AuthContext } from '../context';
import {
  GOOGLE_AUTHORIZE_URL,
  GOOGLE_ISSUER,
  GOOGLE_JWKS_URL,
  GOOGLE_TOKEN_URL,
  OAUTH_STATE_TTL_SECONDS,
  STATE_COOKIE_MAX_AGE_SECONDS
} from '../constants';
import { decodeJwt, verifyWithJwk, type JwtPayload } from '../crypto/jwt';
import { oauthState, pkceChallenge, pkceVerifier } from '../crypto/random';
import { AuthError, err } from '../errors';
import { optBool, optStr, str } from '../wire';
import { createSessionFor } from './core';

const GOOGLE_ISSUERS = new Set(['accounts.google.com', GOOGLE_ISSUER]);

export async function signInSocial(c: AuthContext) {
  const body = c.req.body;
  const provider = str(body, 'provider');
  if (body.idToken !== undefined) throw err(401, 'INVALID_TOKEN');
  const google = c.config.google;
  if (provider !== 'google' || !google) throw err(404, 'PROVIDER_NOT_FOUND');
  const callbackURL = optStr(body, 'callbackURL');
  const errorCallbackURL = optStr(body, 'errorCallbackURL');
  const newUserCallbackURL = optStr(body, 'newUserCallbackURL');
  const loginHint = optStr(body, 'loginHint');
  const requestSignUp = optBool(body, 'requestSignUp');
  optBool(body, 'disableRedirect');
  const scopes = body.scopes;
  if (
    scopes !== undefined &&
    (!Array.isArray(scopes) || !scopes.every((s) => typeof s === 'string'))
  )
    throw new AuthError(400, 'VALIDATION_ERROR', '[body.scopes] Invalid input');

  const state = oauthState();
  const codeVerifier = pkceVerifier();
  await c.store.saveOAuthState(
    state,
    {
      callbackURL: callbackURL ?? null,
      errorURL: errorCallbackURL ?? null,
      newUserURL: newUserCallbackURL ?? null,
      codeVerifier,
      requestSignUp: requestSignUp ?? false
    },
    new Date(Date.now() + OAUTH_STATE_TTL_SECONDS * 1000)
  );
  c.setSignedCookie('state', state, STATE_COOKIE_MAX_AGE_SECONDS);

  const url = new URL(GOOGLE_AUTHORIZE_URL);
  const params: Record<string, string> = {
    response_type: 'code',
    client_id: google.clientId,
    state,
    scope: [
      ...new Set([
        'email',
        'profile',
        'openid',
        ...((scopes as string[]) ?? [])
      ])
    ].join(' '),
    redirect_uri: google.redirectURI,
    code_challenge_method: 'S256',
    code_challenge: pkceChallenge(codeVerifier),
    include_granted_scopes: 'true'
  };
  if (loginHint) params.login_hint = loginHint;
  for (const [key, value] of Object.entries(params))
    url.searchParams.set(key, value);
  c.res.headers.set('location', url.toString());
  return { url: url.toString(), redirect: true };
}

// ------------------------------------------------------------------ callback

let googleKeys: { keys: JsonWebKey[]; fetchedAt: number } | undefined;

async function googleJwks(
  c: AuthContext,
  refresh = false
): Promise<JsonWebKey[]> {
  if (!refresh && googleKeys && Date.now() - googleKeys.fetchedAt < 3600_000)
    return googleKeys.keys;
  const res = await c.deps.fetch(GOOGLE_JWKS_URL);
  if (!res.ok) throw new Error(`Google JWKS answered ${res.status}`);
  const body = (await res.json()) as { keys?: JsonWebKey[] };
  googleKeys = { keys: body.keys ?? [], fetchedAt: Date.now() };
  return googleKeys.keys;
}

/** Verifies a Google ID token: signature, iss, aud and exp. Null when invalid. */
export async function verifyGoogleIdToken(
  c: AuthContext,
  idToken: string,
  clientId: string
): Promise<JwtPayload | null> {
  const decoded = decodeJwt(idToken);
  if (!decoded) return null;
  const kid = decoded.header.kid;
  let keys = await googleJwks(c);
  let jwk = keys.find((k) => (k as { kid?: string }).kid === kid);
  if (!jwk) {
    keys = await googleJwks(c, true);
    jwk = keys.find((k) => (k as { kid?: string }).kid === kid);
  }
  if (!jwk || !verifyWithJwk(decoded, jwk)) return null;
  const { iss, aud, exp } = decoded.payload;
  const audiences = Array.isArray(aud) ? aud : [aud];
  if (typeof iss !== 'string' || !GOOGLE_ISSUERS.has(iss)) return null;
  if (!audiences.includes(clientId)) return null;
  if (typeof exp !== 'number' || exp * 1000 <= Date.now()) return null;
  return decoded.payload;
}

export async function callbackGoogle(c: AuthContext) {
  const input =
    c.req.method === 'POST'
      ? { ...c.req.query, ...(c.req.body as Record<string, string>) }
      : c.req.query;
  const base = c.config.authBaseURL;
  const errorRedirect = (code: string, errorURL?: string | null) => {
    const target = new URL(errorURL || `${base}/error`, base);
    target.searchParams.set('error', code);
    c.clearCookie('state');
    c.res.redirect(target.toString());
    return undefined;
  };
  const google = c.config.google;
  if (!google) return errorRedirect('provider_not_found');
  if (!input.state) return errorRedirect('state_not_found');
  const record = await c.store.takeOAuthState(String(input.state));
  if (!record) return errorRedirect('state_mismatch');
  const cookieState = c.signedCookie('state');
  if (!cookieState || cookieState !== input.state)
    return errorRedirect('state_mismatch', record.errorURL as string | null);
  const errorURL = (record.errorURL as string | null) ?? null;
  if (input.error) return errorRedirect(String(input.error), errorURL);
  if (!input.code) return errorRedirect('no_code', errorURL);

  let tokens: { id_token?: string; scope?: string };
  try {
    const res = await c.deps.fetch(GOOGLE_TOKEN_URL, {
      method: 'POST',
      headers: {
        'content-type': 'application/x-www-form-urlencoded',
        accept: 'application/json'
      },
      body: new URLSearchParams({
        code: String(input.code),
        client_id: google.clientId,
        client_secret: google.clientSecret,
        redirect_uri: google.redirectURI,
        grant_type: 'authorization_code',
        code_verifier: String(record.codeVerifier)
      }).toString()
    });
    if (!res.ok) return errorRedirect('invalid_code', errorURL);
    tokens = (await res.json()) as typeof tokens;
  } catch (error) {
    c.deps.log('Google token exchange failed', error);
    return errorRedirect('invalid_code', errorURL);
  }
  const claims = tokens.id_token
    ? await verifyGoogleIdToken(c, tokens.id_token, google.clientId).catch(
        () => null
      )
    : null;
  if (!claims || typeof claims.sub !== 'string')
    return errorRedirect('unable_to_get_user_info', errorURL);
  if (typeof claims.email !== 'string' || !claims.email)
    return errorRedirect('email_not_found', errorURL);

  const email = claims.email.toLowerCase();
  const emailVerified =
    claims.email_verified === true || claims.email_verified === 'true';
  let isNewUser = false;
  let userId: string;
  const identity = await c.store.findExternalIdentity(
    GOOGLE_ISSUER,
    claims.sub
  );
  if (identity) userId = identity.userId as string;
  else {
    const existing = await c.store.findUserByEmail(email);
    if (existing) {
      if (!emailVerified || !existing.emailVerified)
        return errorRedirect('account_not_linked', errorURL);
      await c.store.linkExternalIdentity({
        issuer: GOOGLE_ISSUER,
        subject: claims.sub,
        userId: existing.id,
        providerId: 'google',
        scope: tokens.scope ?? null
      });
      userId = existing.id;
    } else {
      const user = await c.store.createUser({
        email,
        name: typeof claims.name === 'string' ? claims.name : '',
        firstName:
          typeof claims.given_name === 'string' ? claims.given_name : '',
        lastName:
          typeof claims.family_name === 'string' ? claims.family_name : '',
        image: typeof claims.picture === 'string' ? claims.picture : null,
        emailVerified
      });
      await c.store.linkExternalIdentity({
        issuer: GOOGLE_ISSUER,
        subject: claims.sub,
        userId: user.id,
        providerId: 'google',
        scope: tokens.scope ?? null
      });
      userId = user.id;
      isNewUser = true;
    }
  }
  await createSessionFor(c, userId);
  c.clearCookie('state');
  const target =
    (isNewUser && (record.newUserURL as string | null)) ||
    (record.callbackURL as string | null) ||
    c.config.issuer;
  c.res.redirect(new URL(target, c.config.issuer).toString());
  return undefined;
}
