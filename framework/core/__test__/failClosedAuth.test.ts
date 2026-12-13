import { mockSchemaValidator } from '@forklaunch/validator/tests/mockSchemaValidator';
import { SignJWT } from 'jose';
import { describe, expect, it, vi } from 'vitest';
import { parseRequestAuth } from '../src/http/middleware/request/auth.middleware';
import { validateContractDetails } from '../src/http/router/routerSharedLogic';

/**
 * ROUTES FAIL CLOSED.
 *
 * A non-public route with no auth method used to pass every request: the
 * middleware returned "no error" when `auth` was missing, whatever `access`
 * said, and a route with no `access` at all was never checked. Only `access:
 * 'public'` skips authentication now. Also covered: `requiredScope` enforced on
 * its own, roles AND permissions both enforced when both are declared, and a
 * scope-only protected route no longer rejected outright.
 */

const SECRET = 'fail-closed-test-secret-0123456789abcdef';

async function token(claims: Record<string, unknown> = {}) {
  return new SignJWT({ sub: 'user-1', ...claims })
    .setProtectedHeader({ alg: 'HS256' })
    .setIssuedAt()
    .setExpirationTime('1h')
    .sign(new TextEncoder().encode(SECRET));
}

const jwt = { jwt: { signatureKey: SECRET } };

type Outcome = { status?: number; body?: unknown; passed: boolean };

async function run(
  contractDetails: Record<string, unknown>,
  options: { bearer?: string; globalAuth?: Record<string, unknown> } = {}
): Promise<Outcome> {
  const outcome: Outcome = { passed: false };
  const req = {
    path: '/thing',
    originalUrl: '/thing',
    method: 'GET',
    headers: options.bearer
      ? { authorization: `Bearer ${options.bearer}` }
      : {},
    body: {},
    query: {},
    params: {},
    contractDetails: { name: 'Thing', summary: 'Thing', ...contractDetails },
    schemaValidator: mockSchemaValidator,
    openTelemetryCollector: { warn: vi.fn(), error: vi.fn(), debug: vi.fn() },
    _globalOptions: () => ({ auth: options.globalAuth ?? {} })
  };
  const res = {
    type: () => res,
    status(code: number) {
      outcome.status = code;
      return {
        send(body: unknown) {
          outcome.body = body;
        }
      };
    }
  };
  await parseRequestAuth(req as never, res as never, () => {
    outcome.passed = true;
  });
  return outcome;
}

const validate = (details: Record<string, unknown>) =>
  validateContractDetails(
    {
      name: 'Thing',
      summary: 'Thing',
      responses: { 200: mockSchemaValidator.string },
      ...details
    } as never,
    mockSchemaValidator as never
  );

describe('route definition fails closed', () => {
  it('rejects a route with no access and no auth', () => {
    expect(() => validate({})).toThrow(
      /no access level and no auth configured.*access: 'public'/
    );
  });

  it("rejects access 'authenticated' with no auth", () => {
    expect(() => validate({ access: 'authenticated' })).toThrow(
      /access 'authenticated' requires an auth method/
    );
  });

  it("still rejects 'protected' and 'internal' with no auth", () => {
    expect(() => validate({ access: 'protected' })).toThrow(/protected/);
    expect(() => validate({ access: 'internal' })).toThrow(/HMAC/);
  });

  it('accepts correctly declared routes', () => {
    expect(() => validate({ access: 'public' })).not.toThrow();
    expect(() =>
      validate({ access: 'authenticated', auth: jwt })
    ).not.toThrow();
    expect(() =>
      validate({
        access: 'protected',
        auth: { ...jwt, allowedRoles: new Set(['admin']) }
      })
    ).not.toThrow();
    expect(() =>
      validate({
        access: 'internal',
        auth: { hmac: { secretKeys: { default: 'k' } } }
      })
    ).not.toThrow();
  });

  it('accepts an undeclared access level when auth is configured', () => {
    expect(() => validate({ auth: jwt })).not.toThrow();
  });
});

describe('HMAC configuration', () => {
  const hmac = { secretKeys: {} };

  it.each(['protected', 'internal', 'authenticated', undefined])(
    'rejects requiredScope with access %s even with a scope mapper',
    async (access) => {
      const surfaceScopes = vi.fn(() => new Set(['billing:read']));
      const details = {
        access,
        auth: { hmac, requiredScope: 'billing:read', surfaceScopes }
      };
      expect(() => validate(details)).toThrow(
        /HMAC cannot enforce requiredScope/
      );
      expect(await run(details)).toMatchObject({ status: 500, passed: false });
      expect(surfaceScopes).not.toHaveBeenCalled();
    }
  );

  it.each([
    { allowedRoles: new Set(['member']) },
    { forbiddenPermissions: new Set(['billing:write']) },
    { requiredFeatures: ['billing'] },
    { requireActiveSubscription: true }
  ])('rejects session requirements on internal routes: %o', async (checks) => {
    const details = { access: 'internal', auth: { hmac, ...checks } };
    expect(() => validate(details)).toThrow(/HMAC cannot enforce/);
    expect(await run(details)).toMatchObject({ status: 500, passed: false });
  });

  it('allows plain internal HMAC with shared surfacing hooks', async () => {
    const details = { access: 'internal', auth: { hmac } };
    const surfaceScopes = vi.fn();
    expect(() => validate(details)).not.toThrow();
    const result = await run(details, { globalAuth: { surfaceScopes } });
    expect(result).toMatchObject({ status: 401, passed: false });
    expect(surfaceScopes).not.toHaveBeenCalled();
  });
});

describe('request auth fails closed', () => {
  it.each(['authenticated', 'protected', 'internal', undefined])(
    'rejects access %s with no auth method (defence in depth)',
    async (access) => {
      const outcome = await run({ access }, { bearer: await token() });
      expect(outcome.passed).toBe(false);
      expect(outcome.status).toBe(500);
      expect(outcome.body).toBe(
        'No authorization method configured for this route.'
      );
    }
  );

  it('lets public routes through with no credential', async () => {
    expect((await run({ access: 'public' })).passed).toBe(true);
  });

  it('lets an authenticated route through with a valid token only', async () => {
    const details = { access: 'authenticated', auth: jwt };
    expect((await run(details)).status).toBe(401);
    expect((await run(details, { bearer: 'not-a-jwt' })).status).toBe(403);
    expect((await run(details, { bearer: await token() })).passed).toBe(true);
  });

  it('enforces RBAC on a route with auth but no declared access', async () => {
    const details = { auth: { ...jwt, allowedRoles: new Set(['admin']) } };
    const globalAuth = {
      surfaceRoles: (payload: { roles?: string[] }) =>
        new Set(payload.roles ?? [])
    };
    const denied = await run(details, {
      bearer: await token({ roles: ['viewer'] }),
      globalAuth
    });
    expect(denied.status).toBe(403);
    const allowed = await run(details, {
      bearer: await token({ roles: ['admin'] }),
      globalAuth
    });
    expect(allowed.passed).toBe(true);
  });
});

describe('requiredScope is enforced on its own', () => {
  const details = {
    access: 'protected',
    auth: { ...jwt, requiredScope: 'billing:write' }
  };
  const globalAuth = {
    surfaceScopes: (payload: { scopes?: string[] }) =>
      new Set(payload.scopes ?? [])
  };

  it('rejects a caller without the scope (no hierarchy configured)', async () => {
    const outcome = await run(details, {
      bearer: await token({ scopes: ['billing:read'] }),
      globalAuth
    });
    expect(outcome.status).toBe(403);
    expect(outcome.body).toBe('Invalid scope for operation.');
  });

  it('lets a caller with the scope through (scope-only protected route)', async () => {
    const outcome = await run(details, {
      bearer: await token({ scopes: ['billing:write'] }),
      globalAuth
    });
    expect(outcome.passed).toBe(true);
  });

  it('fails with 500 when no surfaceScopes function exists', async () => {
    const outcome = await run(details, {
      bearer: await token({ scopes: ['billing:write'] })
    });
    expect(outcome.status).toBe(500);
    expect(outcome.passed).toBe(false);
  });

  it('still applies a declared hierarchy', async () => {
    const outcome = await run(
      {
        access: 'protected',
        auth: {
          ...jwt,
          requiredScope: 'read',
          scopeHeirarchy: ['read', 'write']
        }
      },
      { bearer: await token({ scopes: ['read', 'root'] }), globalAuth }
    );
    expect(outcome.status).toBe(403);
  });
});

describe('roles and permissions are both enforced', () => {
  const details = {
    access: 'protected',
    auth: {
      ...jwt,
      allowedPermissions: new Set(['invoice:write']),
      allowedRoles: new Set(['admin'])
    }
  };
  const globalAuth = {
    surfacePermissions: (payload: { permissions?: string[] }) =>
      new Set(payload.permissions ?? []),
    surfaceRoles: (payload: { roles?: string[] }) =>
      new Set(payload.roles ?? [])
  };

  it.each([
    ['allowedRoles', 'forbiddenRoles', 'roles'],
    ['allowedPermissions', 'forbiddenPermissions', 'permissions']
  ])(
    'distinguishes omitted and empty %s with a deny list',
    async (allow, deny, claim) => {
      const denyOnly = {
        access: 'protected',
        auth: { ...jwt, [deny]: new Set(['blocked']) }
      };
      const emptyAllow = {
        ...denyOnly,
        auth: { ...denyOnly.auth, [allow]: new Set<string>() }
      };
      const ordinary = {
        globalAuth,
        bearer: await token({ [claim]: ['ordinary'] })
      };
      const blocked = {
        globalAuth,
        bearer: await token({ [claim]: ['blocked'] })
      };
      expect((await run(denyOnly, ordinary)).passed).toBe(true);
      expect((await run(denyOnly, blocked)).status).toBe(403);
      expect((await run(emptyAllow, ordinary)).status).toBe(403);
      expect((await run(emptyAllow, blocked)).status).toBe(403);
    }
  );

  it('rejects the right permission with the wrong role', async () => {
    const outcome = await run(details, {
      bearer: await token({
        permissions: ['invoice:write'],
        roles: ['viewer']
      }),
      globalAuth
    });
    expect(outcome.status).toBe(403);
    expect(outcome.body).toBe('Invalid Authorization roles.');
  });

  it('rejects the right role with the wrong permission', async () => {
    const outcome = await run(details, {
      bearer: await token({ permissions: ['invoice:read'], roles: ['admin'] }),
      globalAuth
    });
    expect(outcome.status).toBe(403);
    expect(outcome.body).toBe('Invalid Authorization permissions.');
  });

  it('allows a caller with both', async () => {
    const outcome = await run(details, {
      bearer: await token({ permissions: ['invoice:write'], roles: ['admin'] }),
      globalAuth
    });
    expect(outcome.passed).toBe(true);
  });

  it('applies forbidden roles alongside permissions', async () => {
    const outcome = await run(
      {
        access: 'protected',
        auth: {
          ...jwt,
          allowedPermissions: new Set(['invoice:write']),
          forbiddenRoles: new Set(['suspended'])
        }
      },
      {
        bearer: await token({
          permissions: ['invoice:write'],
          roles: ['suspended']
        }),
        globalAuth
      }
    );
    expect(outcome.status).toBe(403);
  });
});
