/**
 * Request context for the auth API: parsed request, response builder, the
 * session behind the request's cookie, and the cookie rules of
 * plan/IAM-BASE-FIPS-AUTH.md sections 3 and 4.
 */
import type { EntityManager } from '@mikro-orm/core';
import type { AuthConfig } from './config';
import {
  SESSION_EXPIRES_IN_SECONDS,
  SESSION_UPDATE_AGE_SECONDS
} from './constants';
import {
  parseCookieHeader,
  serializeCookie,
  signCookieValue,
  verifySignedCookieValue
} from './crypto/cookies';
import type { EmailSender } from './email';
import { unauthorized } from './errors';
import type { SigningKeys } from './jwks';
import { AuthStore, type SessionRow, type UserRow } from './store';

export interface AuthRequest {
  method: string;
  /** Path below the auth base path, starting with `/`. */
  path: string;
  query: Record<string, string>;
  headers: Record<string, string | undefined>;
  body: Record<string, unknown>;
  ip: string | null;
}

export class AuthResponse {
  status = 200;
  headers = new Map<string, string>();
  cookies: string[] = [];
  /** JSON body; `undefined` with `raw` unset means an empty body. */
  json?: unknown;
  raw?: { contentType: string; body: string };

  redirect(location: string, status = 302) {
    this.status = status;
    this.headers.set('location', location);
  }
}

export interface AuthDeps {
  config: AuthConfig;
  em: () => EntityManager;
  keys: SigningKeys;
  email: EmailSender | null;
  fetch: typeof fetch;
  log: (message: string, error?: unknown) => void;
}

export interface CurrentSession {
  session: SessionRow;
  user: UserRow;
}

export class AuthContext {
  readonly res = new AuthResponse();
  readonly cookies: Map<string, string>;
  readonly store: AuthStore;
  private sessionPromise?: Promise<CurrentSession | null>;

  constructor(
    readonly req: AuthRequest,
    readonly deps: AuthDeps
  ) {
    this.cookies = parseCookieHeader(req.headers.cookie);
    this.store = new AuthStore(deps.em());
  }

  get config() {
    return this.deps.config;
  }

  cookieName(name: string) {
    return `${this.config.cookiePrefix}${name}`;
  }

  /** Reads and verifies a signed cookie; null when missing or forged. */
  signedCookie(name: string): string | null {
    return verifySignedCookieValue(
      this.cookies.get(this.cookieName(name)),
      this.config.secret
    );
  }

  setCookie(name: string, value: string, maxAge?: number) {
    this.res.cookies.push(
      serializeCookie(this.cookieName(name), value, {
        maxAge,
        path: '/',
        httpOnly: true,
        secure: this.config.secure,
        sameSite: 'Lax'
      })
    );
  }

  setSignedCookie(name: string, value: string, maxAge?: number) {
    this.setCookie(name, signCookieValue(value, this.config.secret), maxAge);
  }

  clearCookie(name: string) {
    this.setCookie(name, '', 0);
  }

  /** Sets the session cookie: persistent unless the session is "don't remember". */
  setSessionCookie(token: string, dontRemember: boolean) {
    this.res.cookies = this.res.cookies.filter(
      (c) => !c.startsWith(`${this.cookieName('session_token')}=`)
    );
    this.setSignedCookie(
      'session_token',
      token,
      dontRemember ? undefined : SESSION_EXPIRES_IN_SECONDS
    );
    if (dontRemember) this.setSignedCookie('dont_remember', 'true');
  }

  /**
   * The session named by the request's session cookie, or null. An expired
   * session is deleted and its cookie cleared. With `refresh`, a session past
   * its update age is extended (section 4).
   */
  session(options: { refresh?: boolean } = {}): Promise<CurrentSession | null> {
    this.sessionPromise ??= this.loadSession(options.refresh ?? false);
    return this.sessionPromise;
  }

  async requireSession(): Promise<CurrentSession> {
    const current = await this.session();
    if (!current) throw unauthorized();
    return current;
  }

  /** Forget the cached session (after it was replaced or changed). */
  resetSession(next?: CurrentSession | null) {
    this.sessionPromise =
      next === undefined ? undefined : Promise.resolve(next);
  }

  private async loadSession(refresh: boolean): Promise<CurrentSession | null> {
    const token = this.signedCookie('session_token');
    if (!token) return null;
    const session = await this.store.findSessionByToken(token);
    if (!session) {
      this.clearCookie('session_token');
      return null;
    }
    const now = Date.now();
    if (session.expiresAt.getTime() < now) {
      await this.store.deleteSessionById(session.id);
      this.clearCookie('session_token');
      return null;
    }
    const user = await this.store.findUserById(session.userId);
    if (!user) {
      await this.store.deleteSessionById(session.id);
      this.clearCookie('session_token');
      return null;
    }
    const dontRemember =
      session.dontRemember || this.signedCookie('dont_remember') === 'true';
    const due =
      session.expiresAt.getTime() -
        SESSION_EXPIRES_IN_SECONDS * 1000 +
        SESSION_UPDATE_AGE_SECONDS * 1000 <=
      now;
    if (
      refresh &&
      due &&
      !dontRemember &&
      this.req.query.disableRefresh !== 'true'
    ) {
      const updated = await this.store.updateSession(session.id, {
        expiresAt: new Date(now + SESSION_EXPIRES_IN_SECONDS * 1000)
      });
      if (updated) {
        this.setSessionCookie(updated.token, false);
        return { session: updated, user };
      }
    }
    return { session, user };
  }
}
