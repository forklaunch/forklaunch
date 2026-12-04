import { describe, expect, it } from 'vitest';
import {
  QUIET_MS,
  shouldFinalize,
  uuidList,
  vanishedSessions
} from '../domain/auth/betterAuthSync';
import {
  getAuthorizationScope,
  scopedSurfacingPath
} from '../domain/auth/scopedSurfacing';

// The database side (first import, re-runs during a rolling deploy, signed-out
// sessions, finalizing) is exercised end to end against a switched app; see
// docs/changing-projects/iam-base-migration.md. These cover the decisions.
const now = new Date('2026-12-04T12:00:00Z');
const A = '11111111-1111-4111-8111-111111111111';
const B = '22222222-2222-4222-8222-222222222222';
const C = '33333333-3333-4333-8333-333333333333';

describe('better auth sync decisions', () => {
  it('keeps running while a run imports anything or removes sessions', () => {
    expect(
      shouldFinalize(
        { inserted: { session: 1 }, sessionsRemoved: 0 },
        null,
        now
      )
    ).toBe(false);
    expect(
      shouldFinalize({ inserted: {}, sessionsRemoved: 2 }, null, now)
    ).toBe(false);
  });

  it('keeps running until Better Auth has been quiet for QUIET_MS', () => {
    const recent = new Date(now.getTime() - QUIET_MS + 1000);
    const old = new Date(now.getTime() - QUIET_MS);
    expect(
      shouldFinalize({ inserted: { user: 0 }, sessionsRemoved: 0 }, recent, now)
    ).toBe(false);
    expect(
      shouldFinalize({ inserted: { user: 0 }, sessionsRemoved: 0 }, old, now)
    ).toBe(true);
    expect(
      shouldFinalize({ inserted: {}, sessionsRemoved: 0 }, null, now)
    ).toBe(true);
  });

  it('removes only imported sessions Better Auth no longer has', () => {
    expect(vanishedSessions([A, B, C], new Set([A, C]))).toEqual([B]);
    expect(vanishedSessions([], new Set([A]))).toEqual([]);
  });

  it('only inlines UUIDs into SQL', () => {
    expect(uuidList([A, B])).toBe(`('${A}', '${B}')`);
    expect(uuidList([A], true)).toBe(`('${A}')`);
    expect(() => uuidList(["x'); drop table user; --"])).toThrow(/Not a UUID/);
  });
});

describe('scoped surfacing', () => {
  it('needs a user, an active organization and a session, all UUIDs', () => {
    expect(
      getAuthorizationScope({ sub: A, activeOrganizationId: B, sessionId: C })
    ).toEqual({
      userId: A,
      organizationId: B,
      sessionId: C
    });
    expect(
      getAuthorizationScope({
        sub: A,
        activeOrganizationId: null,
        sessionId: C
      })
    ).toBeNull();
    expect(
      getAuthorizationScope({ sub: A, activeOrganizationId: B })
    ).toBeNull();
    expect(
      getAuthorizationScope({ sub: 'x', activeOrganizationId: B, sessionId: C })
    ).toBeNull();
  });

  it('binds every scope part into the signed path', () => {
    expect(
      scopedSurfacingPath(
        { userId: A, organizationId: B, sessionId: C },
        'roles'
      )
    ).toBe(`/user/${A}/organizations/${B}/sessions/${C}/surface-roles`);
  });
});
