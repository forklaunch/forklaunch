// ForkLaunch routes under the auth base path (plan/IAM-BASE-FIPS-AUTH.md
// section 9.8), unchanged from blueprint/iam-better-auth/server.ts.
import type { AuthContext } from '../context';
import { isTrustedOrigin } from '../config';
import { issueJwt } from './core';

function trustedCallback(c: AuthContext, value: string): URL | null {
  try {
    const callback = new URL(value, new URL('/', c.config.issuer));
    if (
      !['http:', 'https:'].includes(callback.protocol) ||
      callback.username ||
      callback.password ||
      !isTrustedOrigin(c.config, callback.href, { allowRelativePaths: false })
    )
      return null;
    return callback;
  } catch {
    return null;
  }
}

/** JSON literals embedded in HTML must not contain an HTML script terminator. */
function scriptJson(value: unknown): string {
  return JSON.stringify(value).replace(/[<>&\u2028\u2029]/g, (character) => {
    const code = character.charCodeAt(0).toString(16).padStart(4, '0');
    return `\\u${code}`;
  });
}

const text = (c: AuthContext, status: number, body: string) => {
  c.res.status = status;
  c.res.raw = { contentType: 'text/plain; charset=utf-8', body };
  return undefined;
};

export async function testCallback(c: AuthContext) {
  const callbackUrl = c.req.query.callbackUrl;
  if (!callbackUrl) return text(c, 400, 'Missing callbackUrl');
  const callback = trustedCallback(c, callbackUrl);
  if (!callback) return text(c, 400, 'Invalid callbackUrl');
  const current = await c.session();
  const token = current ? await issueJwt(c, current.session, current.user) : '';
  c.res.cookies = [];
  c.clearCookie('session_token');
  callback.hash = new URLSearchParams({
    token,
    sessionToken: current?.session.token ?? '',
    email: current?.user.email ?? 'unknown'
  }).toString();
  c.res.redirect(callback.href);
  return undefined;
}

export async function oauthRedirect(c: AuthContext) {
  const q = c.req.query;
  const callback = q.callbackURL ? trustedCallback(c, q.callbackURL) : null;
  if (!callback) return text(c, 400, 'Invalid callbackURL');
  const base = c.config.authBaseURL;
  const sso = q.endpoint === 'sso';
  const endpoint = `${c.config.basePath}${sso ? '/sign-in/sso' : '/sign-in/social'}`;
  const intermediate = `${base}/test-callback?callbackUrl=${encodeURIComponent(callback.href)}`;
  const body = sso
    ? { organizationId: q.organizationId ?? '', callbackURL: intermediate }
    : { provider: q.provider ?? '', callbackURL: intermediate };
  c.res.raw = {
    contentType: 'text/html; charset=utf-8',
    body: `<!DOCTYPE html><html><body><p>Redirecting…</p><script>
    fetch(${scriptJson(endpoint)}, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: ${scriptJson(JSON.stringify(body))},
      credentials: 'include',
    })
    .then(function(r) { return r.json(); })
    .then(function(data) {
      if (data.url) window.location.href = data.url;
      else document.body.innerText = 'Error: ' + JSON.stringify(data);
    })
    .catch(function(e) { document.body.innerText = 'Error: ' + e.message; });
  </script></body></html>`
  };
  return undefined;
}
