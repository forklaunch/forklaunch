/**
 * Organization-scoped role and permission surfacing for other services, as
 * iam-better-auth serves it: the roles a user holds come from their auth
 * membership (`auth_member`) in the session's active organization, checked
 * against that exact session. Decisions are never cached, so a removed member
 * or changed role takes effect on the next request.
 */
import type { EntityManager } from '@mikro-orm/core';
import { PERMISSIONS, ROLES } from '@forklaunch/blueprint-core';
import {
  AuthSession,
  Member,
  OrganizationRole
} from '../../persistence/entities';

export interface AuthorizationScope {
  userId: string;
  organizationId: string;
  sessionId: string;
}

const UUID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;

/** The scope a verified JWT carries, or null when any part is missing. */
export function getAuthorizationScope(payload: {
  sub?: unknown;
  activeOrganizationId?: unknown;
  sessionId?: unknown;
}): AuthorizationScope | null {
  if (!payload || typeof payload !== 'object') return null;
  const { sub, activeOrganizationId, sessionId } = payload;
  if (
    ![sub, activeOrganizationId, sessionId].every(
      (v) => typeof v === 'string' && UUID.test(v)
    )
  )
    return null;
  return {
    userId: sub as string,
    organizationId: activeOrganizationId as string,
    sessionId: sessionId as string
  };
}

/** The full path the HMAC verifier checks; every scope part is bound into it. */
export function scopedSurfacingPath(
  scope: AuthorizationScope,
  resource: 'roles' | 'permissions'
): string {
  return `/user/${encodeURIComponent(scope.userId)}/organizations/${encodeURIComponent(scope.organizationId)}/sessions/${encodeURIComponent(scope.sessionId)}/surface-${resource}`;
}

/** Platform permissions of the built-in organization roles (contract 8.2). */
export const organizationRolePermissions: Record<string, string[]> = {
  owner: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE],
  [ROLES.ADMIN]: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE],
  [ROLES.EDITOR]: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE],
  [ROLES.VIEWER]: [PERMISSIONS.PLATFORM_READ],
  [ROLES.SYSTEM]: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE]
};

/** Role names of the current membership, or [] when the scope does not hold. */
export async function surfaceScopedRoles(
  em: EntityManager,
  scope: AuthorizationScope
): Promise<string[]> {
  if (
    !getAuthorizationScope({
      sub: scope.userId,
      activeOrganizationId: scope.organizationId,
      sessionId: scope.sessionId
    })
  )
    return [];
  // Never choose another session for this user, even if it is newer.
  const session = await em.findOne(
    AuthSession,
    {
      id: scope.sessionId,
      userId: scope.userId,
      activeOrganizationId: scope.organizationId,
      expiresAt: { $gt: new Date() }
    } as never,
    { refresh: true }
  );
  if (!session) return [];
  const member = (await em.findOne(
    Member,
    { userId: scope.userId, organizationId: scope.organizationId } as never,
    { refresh: true }
  )) as { role?: string } | null;
  if (!member?.role) return [];
  return member.role
    .split(',')
    .map((role) => role.trim())
    .filter(Boolean);
}

/**
 * Platform permissions of the current membership: built-in roles from
 * organizationRolePermissions, custom roles from their `platform` statement.
 */
export async function surfaceScopedPermissions(
  em: EntityManager,
  scope: AuthorizationScope
): Promise<string[]> {
  const roles = await surfaceScopedRoles(em, scope);
  const permissions = new Set<string>();
  const custom: string[] = [];
  for (const role of roles) {
    const builtin = organizationRolePermissions[role];
    if (builtin) builtin.forEach((p) => permissions.add(p));
    else custom.push(role);
  }
  if (custom.length) {
    const rows = (await em.find(
      OrganizationRole,
      { organizationId: scope.organizationId, role: { $in: custom } } as never,
      { refresh: true }
    )) as { permission?: Record<string, string[]> }[];
    for (const row of rows)
      for (const p of row.permission?.platform ?? []) permissions.add(p);
  }
  return [...permissions];
}
