// Organization access control (plan/IAM-BASE-FIPS-AUTH.md section 8.2):
// Better Auth's default organization statements merged with the ForkLaunch
// platform statement. Ported from Better Auth (MIT),
// better-auth/src/plugins/organization/access/statement.ts.
import { PERMISSIONS, ROLES } from '@forklaunch/blueprint-core';

export type Statements = Record<string, readonly string[]>;

export const STATEMENT: Statements = {
  organization: ['update', 'delete'],
  member: ['create', 'update', 'delete'],
  invitation: ['create', 'cancel'],
  team: ['create', 'update', 'delete'],
  ac: ['create', 'read', 'update', 'delete'],
  platform: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE]
};

const platformAll = [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE];

export const BUILT_IN_ROLES: Record<string, Statements> = {
  owner: { ...STATEMENT },
  [ROLES.ADMIN]: {
    organization: ['update'],
    member: ['create', 'update', 'delete'],
    invitation: ['create', 'cancel'],
    team: ['create', 'update', 'delete'],
    ac: ['create', 'read', 'update', 'delete'],
    platform: platformAll
  },
  [ROLES.EDITOR]: { ac: ['read'], platform: platformAll },
  [ROLES.VIEWER]: { ac: ['read'], platform: [PERMISSIONS.PLATFORM_READ] },
  [ROLES.SYSTEM]: { ac: ['read'], platform: platformAll }
};

export const isBuiltInRole = (role: string) =>
  Object.prototype.hasOwnProperty.call(BUILT_IN_ROLES, role);

/** Roles are stored as one comma-separated string. */
export const parseRoles = (role: string | string[]): string[] =>
  (Array.isArray(role) ? role : role.split(','))
    .map((r) => r.trim())
    .filter(Boolean);

/** Every resource named must be in the statement. */
export function invalidResources(
  permission: Record<string, unknown>
): string[] {
  return Object.keys(permission).filter(
    (resource) => !Object.prototype.hasOwnProperty.call(STATEMENT, resource)
  );
}

/**
 * True when the union of the grants of `roles` covers every requested action.
 * Custom roles come from the organization's organization_role rows.
 */
export function rolesAuthorize(
  roles: string[],
  requested: Record<string, readonly string[]>,
  customRoles: Map<string, Record<string, string[]>>
): boolean {
  const granted = new Map<string, Set<string>>();
  for (const role of roles) {
    const statements = BUILT_IN_ROLES[role] ?? customRoles.get(role);
    if (!statements) continue;
    for (const [resource, actions] of Object.entries(statements)) {
      const set = granted.get(resource) ?? new Set<string>();
      for (const action of actions) set.add(action);
      granted.set(resource, set);
    }
  }
  const entries = Object.entries(requested);
  if (entries.length === 0) return false;
  return entries.every(([resource, actions]) => {
    const set = granted.get(resource);
    return Boolean(set) && actions.every((action) => set?.has(action));
  });
}
