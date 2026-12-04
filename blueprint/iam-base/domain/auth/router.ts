/**
 * The auth API dispatcher: route table, origin checks, rate limiting and
 * error mapping (plan/IAM-BASE-FIPS-AUTH.md sections 2 and 9). Independent of
 * the HTTP framework; api/routes/auth.routes.ts adapts it to Express.
 */
import { withEncryptionContext } from '@forklaunch/core/persistence';
import { isTrustedOrigin, matchesOriginPattern } from './config';
import {
  AuthContext,
  type AuthDeps,
  type AuthRequest,
  type AuthResponse
} from './context';
import { AuthError, forbidden } from './errors';
import * as core from './routes/core';
import * as email from './routes/email';
import * as fl from './routes/forklaunch';
import * as hooks from './routes/hooks';
import * as org from './routes/organization';
import * as social from './routes/social';

/** Accounts and signing keys belong to the IAM service, not a business tenant. */
export const AUTH_ENCRYPTION_CONTEXT = 'iam:identity-service:v1';

type Handler = (c: AuthContext) => Promise<unknown>;

const routes: Record<string, Handler> = {
  'GET /ok': core.ok,
  'POST /sign-up/email': core.signUpEmail,
  'POST /sign-in/email': core.signInEmail,
  'GET /get-session': core.getSession,
  'POST /get-session': core.postGetSession,
  'POST /sign-out': core.signOut,
  'POST /update-user': core.updateUser,
  'POST /change-password': core.changePassword,
  'GET /list-sessions': core.listSessions,
  'POST /revoke-session': core.revokeSession,
  'POST /revoke-sessions': core.revokeSessions,
  'POST /revoke-other-sessions': core.revokeOtherSessions,
  'GET /error': core.errorPage,
  'GET /token': core.token,
  'GET /jwks': core.jwks,
  'POST /sign-in/social': social.signInSocial,
  'GET /callback/google': social.callbackGoogle,
  'POST /callback/google': social.callbackGoogle,
  'POST /send-verification-email': email.sendVerificationEmailRoute,
  'GET /verify-email': email.verifyEmail,
  'POST /request-password-reset': email.requestPasswordReset,
  'POST /reset-password': email.resetPassword,
  'POST /organization/create': org.createOrganization,
  'POST /organization/check-slug': org.checkSlug,
  'GET /organization/list': org.listOrganizations,
  'POST /organization/set-active': org.setActiveOrganization,
  'GET /organization/get-organization': org.getOrganization,
  'GET /organization/get-full-organization': org.getFullOrganization,
  'POST /organization/update': org.updateOrganization,
  'POST /organization/delete': org.deleteOrganization,
  'POST /organization/leave': org.leaveOrganization,
  'GET /organization/get-active-member': org.getActiveMember,
  'GET /organization/get-active-member-role': org.getActiveMemberRole,
  'GET /organization/list-members': org.listMembers,
  'POST /organization/remove-member': org.removeMember,
  'POST /organization/update-member-role': org.updateMemberRole,
  'POST /organization/has-permission': org.hasPermission,
  'POST /organization/invite-member': org.inviteMember,
  'GET /organization/list-invitations': org.listInvitations,
  'GET /organization/list-user-invitations': org.listUserInvitations,
  'GET /organization/get-invitation': org.getInvitation,
  'POST /organization/accept-invitation': org.acceptInvitation,
  'POST /organization/reject-invitation': org.rejectInvitation,
  'POST /organization/cancel-invitation': org.cancelInvitation,
  'POST /organization/create-team': org.createTeam,
  'GET /organization/list-teams': org.listTeams,
  'POST /organization/update-team': org.updateTeam,
  'POST /organization/remove-team': org.removeTeam,
  'POST /organization/set-active-team': org.setActiveTeam,
  'GET /organization/list-user-teams': org.listUserTeams,
  'GET /organization/list-team-members': org.listTeamMembers,
  'POST /organization/add-team-member': org.addTeamMember,
  'POST /organization/remove-team-member': org.removeTeamMember,
  'POST /organization/create-role': org.createRole,
  'GET /organization/list-roles': org.listRoles,
  'GET /organization/get-role': org.getRole,
  'POST /organization/update-role': org.updateRole,
  'POST /organization/delete-role': org.deleteRole,
  'GET /test-callback': fl.testCallback,
  'GET /oauth-redirect': fl.oauthRedirect
};

const hookRoutes: Record<string, Handler> = {
  'POST /__conformance/verify-email': hooks.hookVerifyEmail,
  'POST /__conformance/seed-user': hooks.hookSeedUser,
  'GET /__conformance/password-hash': hooks.hookPasswordHash,
  'POST /__conformance/rotate-signing-key': hooks.hookRotateSigningKey
};

/** Every in-scope route, for documentation and tests. */
export const AUTH_ROUTES = Object.keys(routes);

function resolve(
  method: string,
  path: string,
  hooksEnabled: boolean
): Handler | null {
  const key = `${method} ${path}`;
  if (routes[key]) return routes[key];
  if (hooksEnabled && hookRoutes[key]) return hookRoutes[key];
  const reset = /^\/reset-password\/([^/]+)$/.exec(path);
  if (method === 'GET' && reset) {
    const token = decodeURIComponent(reset[1]);
    return (c) => email.resetPasswordCallback(c, token);
  }
  return null;
}

/** Better Auth's originCheckMiddleware: every POST needs a trusted Origin (or Referer). */
function checkOrigin(c: AuthContext) {
  if (c.req.method !== 'POST') return;
  const origin = c.req.headers.origin || c.req.headers.referer || '';
  if (!origin || origin === 'null') throw forbidden('MISSING_OR_NULL_ORIGIN');
  if (!c.config.trustedOrigins.some((p) => matchesOriginPattern(origin, p)))
    throw forbidden('INVALID_ORIGIN');
  const body = c.req.body;
  const checks: [unknown, Parameters<typeof forbidden>[0]][] = [
    [body.callbackURL ?? c.req.query.callbackURL, 'INVALID_CALLBACK_URL'],
    [body.redirectTo, 'INVALID_REDIRECT_URL'],
    [body.errorCallbackURL, 'INVALID_ERROR_CALLBACK_URL'],
    [body.newUserCallbackURL, 'INVALID_NEW_USER_CALLBACK_URL']
  ];
  for (const [url, code] of checks) {
    if (!url) continue;
    if (typeof url !== 'string')
      throw new AuthError(
        400,
        'VALIDATION_ERROR',
        `Invalid ${code}: expected a string`
      );
    if (!isTrustedOrigin(c.config, url, { allowRelativePaths: true }))
      throw forbidden(code);
  }
}

// ------------------------------------------------------------------ rate limit

const windows = new Map<string, { start: number; count: number }>();

/** Better Auth's production defaults: 100 / 10 s, 3 / 10 s on sign-in and sign-up. */
function rateLimited(c: AuthContext): number | null {
  if (!c.config.production) return null;
  const xff = c.req.headers['x-forwarded-for'];
  const ip = (xff ? xff.split(',')[0].trim() : c.req.ip) ?? 'unknown';
  const strict = /^\/sign-(in|up)\//.test(c.req.path);
  const max = strict ? 3 : 100;
  const windowMs = 10_000;
  const key = `${ip}|${c.req.path}`;
  const now = Date.now();
  const entry = windows.get(key);
  if (!entry || now - entry.start >= windowMs) {
    windows.set(key, { start: now, count: 1 });
    if (windows.size > 50_000)
      for (const [k, v] of windows)
        if (now - v.start >= windowMs) windows.delete(k);
    return null;
  }
  entry.count += 1;
  if (entry.count > max)
    return Math.ceil((entry.start + windowMs - now) / 1000);
  return null;
}

/** Handles one request below the auth base path. Never throws. */
export async function handleAuthRequest(
  req: AuthRequest,
  deps: AuthDeps
): Promise<AuthResponse> {
  return withEncryptionContext(AUTH_ENCRYPTION_CONTEXT, async () => {
    const c = new AuthContext(req, deps);
    const handler = resolve(
      req.method,
      req.path,
      Boolean(deps.config.hooksToken)
    );
    if (!handler) {
      c.res.status = 404;
      return c.res;
    }
    try {
      const retryAfter = rateLimited(c);
      if (retryAfter !== null) {
        c.res.status = 429;
        c.res.headers.set('x-retry-after', String(retryAfter));
        c.res.json = {
          code: 'TOO_MANY_REQUESTS',
          message: 'Too many requests. Please try again later.'
        };
        return c.res;
      }
      checkOrigin(c);
      const result = await handler(c);
      if (result !== undefined) c.res.json = result;
      else if (c.res.raw === undefined && !c.res.headers.has('location'))
        c.res.json = null;
    } catch (error) {
      if (error instanceof AuthError) {
        c.res.status = error.status;
        c.res.headers.delete('location');
        c.res.json = { code: error.code, message: error.message };
      } else {
        deps.log(`auth ${req.method} ${req.path} failed`, error);
        c.res.status = 500;
        c.res.headers.delete('location');
        c.res.cookies = [];
        c.res.json = {
          code: 'INTERNAL_SERVER_ERROR',
          message: 'Internal Server Error'
        };
      }
    }
    return c.res;
  });
}
