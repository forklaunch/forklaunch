/**
 * Request validation and wire serialization in Better Auth's shapes
 * (plan/IAM-BASE-FIPS-AUTH.md sections 2 and 9).
 */
import { AuthError, validationError } from './errors';
import type {
  InvitationRow,
  MemberRow,
  OrganizationRoleRow,
  OrganizationRow,
  SessionRow,
  TeamMemberRow,
  TeamRow,
  UserRow
} from './store';

type Body = Record<string, unknown>;

const describe = (value: unknown) =>
  value === undefined
    ? 'undefined'
    : value === null
      ? 'null'
      : Array.isArray(value)
        ? 'array'
        : typeof value;

export function str(body: Body, field: string): string {
  const value = body[field];
  if (typeof value !== 'string')
    throw validationError(
      field,
      `Invalid input: expected string, received ${describe(value)}`
    );
  return value;
}

export function optStr(body: Body, field: string): string | undefined {
  const value = body[field];
  if (value === undefined) return undefined;
  if (typeof value !== 'string')
    throw validationError(
      field,
      `Invalid input: expected string, received ${describe(value)}`
    );
  return value;
}

/** Optional string that may also be null (e.g. organizationId: null clears). */
export function optNullableStr(
  body: Body,
  field: string
): string | null | undefined {
  if (body[field] === null) return null;
  return optStr(body, field);
}

export function optBool(body: Body, field: string): boolean | undefined {
  const value = body[field];
  if (value === undefined) return undefined;
  if (typeof value !== 'boolean')
    throw validationError(
      field,
      `Invalid input: expected boolean, received ${describe(value)}`
    );
  return value;
}

export function optObject(
  body: Body,
  field: string
): Record<string, unknown> | undefined {
  const value = body[field];
  if (value === undefined) return undefined;
  if (!value || typeof value !== 'object' || Array.isArray(value))
    throw validationError(
      field,
      `Invalid input: expected record, received ${describe(value)}`
    );
  return value as Record<string, unknown>;
}

export function obj(body: Body, field: string): Record<string, unknown> {
  const value = optObject(body, field);
  if (!value)
    throw validationError(
      field,
      'Invalid input: expected record, received undefined'
    );
  return value;
}

/** A role given as a string or an array of strings. */
export function roleInput(body: Body, field = 'role'): string[] {
  const value = body[field];
  if (typeof value === 'string') return [value];
  if (Array.isArray(value) && value.every((v) => typeof v === 'string'))
    return value as string[];
  throw validationError(field, 'Invalid input');
}

/** Permission map: resource -> list of actions. */
export function permissionInput(
  body: Body,
  field: string
): Record<string, string[]> {
  const value = obj(body, field);
  for (const actions of Object.values(value))
    if (!Array.isArray(actions) || !actions.every((a) => typeof a === 'string'))
      throw validationError(field, 'Invalid input');
  return value as Record<string, string[]>;
}

// zod 4's z.email() pattern (the one Better Auth validates with).
const EMAIL =
  /^(?!\.)(?!.*\.\.)([A-Za-z0-9_'+\-.]*)[A-Za-z0-9_+-]@([A-Za-z0-9][A-Za-z0-9-]*\.)+[A-Za-z]{2,}$/;

export function emailField(body: Body, field = 'email'): string {
  const value = str(body, field);
  if (!EMAIL.test(value)) throw validationError(field, 'Invalid email address');
  return value.trim().toLowerCase();
}

export function missingField(field: string) {
  return new AuthError(400, 'MISSING_FIELD', `${field} is required`);
}

// ------------------------------------------------------------------ output

const iso = (d: Date | string | null | undefined) =>
  d == null ? null : new Date(d).toISOString();

/** User object (section 9.1). With `omitNull`, unset optional fields are left out (sign-up). */
export function userJson(u: UserRow, { omitNull = false } = {}) {
  const out: Record<string, unknown> = {
    id: u.id,
    name: u.name,
    email: u.email,
    emailVerified: u.emailVerified,
    image: u.image,
    createdAt: iso(u.createdAt),
    updatedAt: iso(u.updatedAt),
    firstName: u.firstName,
    lastName: u.lastName,
    phoneNumber: u.phoneNumber
  };
  if (omitNull)
    for (const key of ['image', 'phoneNumber'])
      if (out[key] == null) delete out[key];
  return out;
}

export function sessionJson(s: SessionRow) {
  return {
    id: s.id,
    token: s.token,
    userId: s.userId,
    expiresAt: iso(s.expiresAt),
    createdAt: iso(s.createdAt),
    updatedAt: iso(s.updatedAt),
    ipAddress: s.ipAddress,
    userAgent: s.userAgent,
    activeOrganizationId: s.activeOrganizationId,
    activeTeamId: s.activeTeamId
  };
}

export function organizationJson(
  o: OrganizationRow,
  { omitNull = false } = {}
) {
  const out: Record<string, unknown> = {
    id: o.id,
    name: o.name,
    slug: o.slug,
    logo: o.logo,
    metadata: o.metadata,
    createdAt: iso(o.createdAt),
    domain: o.domain,
    subscription: o.subscription,
    status: o.status
  };
  if (omitNull)
    for (const [key, value] of Object.entries(out))
      if (value == null) delete out[key];
  return out;
}

export function memberJson(m: MemberRow) {
  return {
    id: m.id,
    organizationId: m.organizationId,
    userId: m.userId,
    role: m.role,
    createdAt: iso(m.createdAt)
  };
}

export function memberWithUserJson(m: MemberRow, u: UserRow | undefined) {
  return {
    ...memberJson(m),
    user: u ? { id: u.id, name: u.name, email: u.email, image: u.image } : null
  };
}

export function invitationJson(i: InvitationRow) {
  return {
    id: i.id,
    organizationId: i.organizationId,
    email: i.email,
    role: i.role,
    status: i.status,
    inviterId: i.inviterId,
    expiresAt: iso(i.expiresAt),
    createdAt: iso(i.createdAt),
    teamId: i.teamId
  };
}

export function teamJson(t: TeamRow) {
  return {
    id: t.id,
    name: t.name,
    organizationId: t.organizationId,
    createdAt: iso(t.createdAt),
    updatedAt: iso(t.updatedAt)
  };
}

export function teamMemberJson(t: TeamMemberRow) {
  return {
    id: t.id,
    teamId: t.teamId,
    userId: t.userId,
    createdAt: iso(t.createdAt)
  };
}

export function roleJson(r: OrganizationRoleRow) {
  return {
    id: r.id,
    organizationId: r.organizationId,
    role: r.role,
    permission: r.permission,
    createdAt: iso(r.createdAt),
    updatedAt: iso(r.updatedAt)
  };
}
