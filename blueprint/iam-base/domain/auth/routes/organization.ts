// Organization plugin routes (plan/IAM-BASE-FIPS-AUTH.md sections 8 and
// 9.4-9.7). Behavior ported from Better Auth (MIT),
// better-auth/src/plugins/organization/routes/crud-org.ts, crud-members.ts,
// crud-invites.ts, crud-team.ts and crud-access-control.ts (1.7.29).
import {
  BUILT_IN_ROLES,
  invalidResources,
  isBuiltInRole,
  parseRoles,
  rolesAuthorize,
  type Statements
} from '../accessControl';
import type { AuthContext, CurrentSession } from '../context';
import {
  INVITATION_EXPIRES_IN_SECONDS,
  INVITATION_LIMIT,
  MEMBERSHIP_LIMIT
} from '../constants';
import { AuthError, badRequest, forbidden, type ErrorCode } from '../errors';
import type { InvitationRow, MemberRow, OrganizationRow } from '../store';
import {
  emailField,
  invitationJson,
  memberJson,
  memberWithUserJson,
  obj,
  optBool,
  optNullableStr,
  optObject,
  optStr,
  organizationJson,
  permissionInput,
  roleInput,
  roleJson,
  str,
  teamJson,
  teamMemberJson
} from '../wire';

const OWNER = 'owner';

const roleNotFound = (role: string) =>
  new AuthError(400, 'ROLE_NOT_FOUND', `Role not found: ${role}`);

async function customRoles(c: AuthContext, organizationId: string) {
  const roles = await c.store.listRoles(organizationId);
  return new Map(roles.map((r) => [r.role, r.permission]));
}

async function can(
  c: AuthContext,
  member: MemberRow,
  permissions: Statements
): Promise<boolean> {
  return rolesAuthorize(
    parseRoles(member.role),
    permissions,
    await customRoles(c, member.organizationId)
  );
}

async function requirePermission(
  c: AuthContext,
  member: MemberRow,
  permissions: Statements,
  code: ErrorCode
) {
  if (!(await can(c, member, permissions))) throw forbidden(code);
}

/** organizationId from the input, else the session's active organization. */
function orgIdOf(current: CurrentSession, input: unknown): string | null {
  return typeof input === 'string' && input
    ? input
    : current.session.activeOrganizationId;
}

async function membership(
  c: AuthContext,
  organizationId: string,
  userId: string,
  missing: () => AuthError = () => badRequest('MEMBER_NOT_FOUND')
): Promise<MemberRow> {
  const member = await c.store.findMember(organizationId, userId);
  if (!member) throw missing();
  return member;
}

async function assertRolesExist(
  c: AuthContext,
  organizationId: string,
  roles: string[]
) {
  const custom = await customRoles(c, organizationId);
  for (const role of roles)
    if (!isBuiltInRole(role) && !custom.has(role)) throw roleNotFound(role);
}

async function setActive(
  c: AuthContext,
  current: CurrentSession,
  patch: { activeOrganizationId?: string | null; activeTeamId?: string | null }
) {
  const updated = await c.store.updateSession(current.session.id, patch);
  if (updated) {
    c.resetSession({ session: updated, user: current.user });
    c.setSessionCookie(updated.token, updated.dontRemember);
  }
  return updated;
}

const ORG_FIELDS = ['domain', 'subscription', 'status'] as const;
// iam-base keeps the directory's organization status enum (and its check
// constraint), so only its two values are accepted.
const ORG_STATUSES = new Set(['active', 'inactive']);
function assertStatus(status: string | undefined) {
  if (status !== undefined && !ORG_STATUSES.has(status))
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[body.status] Invalid option: expected one of "active"|"inactive"'
    );
}

// ------------------------------------------------------------------ organizations

export async function createOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const name = str(body, 'name');
  const slug = str(body, 'slug');
  const logo = optStr(body, 'logo');
  const metadata = optObject(body, 'metadata');
  const keepCurrent = optBool(body, 'keepCurrentActiveOrganization') ?? false;
  const extra: Record<string, string | undefined> = {};
  for (const field of ORG_FIELDS) extra[field] = optStr(body, field);
  assertStatus(extra.status);
  if (await c.store.findOrganizationBySlug(slug))
    throw badRequest('ORGANIZATION_ALREADY_EXISTS');
  let organization: OrganizationRow;
  try {
    organization = await c.store.createOrganization({
      name,
      slug,
      logo: logo ?? null,
      metadata: metadata ?? null,
      domain: extra.domain ?? null,
      subscription: extra.subscription ?? 'free',
      status: extra.status ?? 'active'
    });
  } catch (error) {
    if (await c.store.findOrganizationBySlug(slug))
      throw badRequest('ORGANIZATION_ALREADY_EXISTS');
    throw error;
  }
  const member = await c.store.createMember({
    organizationId: organization.id,
    userId: current.user.id,
    role: OWNER
  });
  const team = await c.store.createTeam(organization.id, organization.name);
  await c.store.addTeamMember(team.id, current.user.id);
  if (!keepCurrent)
    await setActive(c, current, {
      activeOrganizationId: organization.id,
      activeTeamId: team.id
    });
  return {
    ...organizationJson(organization, { omitNull: true }),
    members: [memberJson(member)]
  };
}

export async function checkSlug(c: AuthContext) {
  await c.requireSession();
  const slug = str(c.req.body, 'slug');
  if (await c.store.findOrganizationBySlug(slug))
    throw badRequest('ORGANIZATION_SLUG_ALREADY_TAKEN');
  return { status: true };
}

export async function listOrganizations(c: AuthContext) {
  const { user } = await c.requireSession();
  return (await c.store.listOrganizationsForUser(user.id)).map((o) =>
    organizationJson(o)
  );
}

export async function setActiveOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  let organizationId = optNullableStr(body, 'organizationId');
  const organizationSlug = optStr(body, 'organizationSlug');
  if (organizationId === null) {
    if (current.session.activeOrganizationId)
      await setActive(c, current, { activeOrganizationId: null });
    return null;
  }
  if (!organizationId && !organizationSlug) {
    if (!current.session.activeOrganizationId) return null;
    organizationId = current.session.activeOrganizationId;
  }
  if (organizationSlug && !organizationId) {
    const bySlug = await c.store.findOrganizationBySlug(organizationSlug);
    if (!bySlug) throw badRequest('ORGANIZATION_NOT_FOUND');
    organizationId = bySlug.id;
  }
  if (!organizationId) throw badRequest('ORGANIZATION_NOT_FOUND');
  if (!(await c.store.findMember(organizationId, current.user.id))) {
    if (current.session.activeOrganizationId)
      await c.store.clearActiveOrganization(current.session.id);
    throw forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION');
  }
  const organization = await c.store.findOrganizationById(organizationId);
  if (!organization) throw badRequest('ORGANIZATION_NOT_FOUND');
  await setActive(c, current, { activeOrganizationId: organization.id });
  return organizationJson(organization);
}

async function organizationFromQuery(c: AuthContext, current: CurrentSession) {
  const { organizationId, organizationSlug } = c.req.query;
  const id =
    organizationSlug || organizationId || current.session.activeOrganizationId;
  if (!id) return null;
  const organization = organizationSlug
    ? await c.store.findOrganizationBySlug(id)
    : await c.store.findOrganizationById(id);
  if (!organization) throw badRequest('ORGANIZATION_NOT_FOUND');
  if (!(await c.store.findMember(organization.id, current.user.id)))
    throw forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION');
  return organization;
}

export async function getOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const organization = await organizationFromQuery(c, current);
  return organization ? organizationJson(organization) : null;
}

export async function getFullOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const organization = await organizationFromQuery(c, current);
  if (!organization) return null;
  const limit = Number(c.req.query.membersLimit ?? MEMBERSHIP_LIMIT);
  const { members } = await c.store.listMembers(organization.id, {
    limit: Number.isFinite(limit) && limit > 0 ? limit : MEMBERSHIP_LIMIT
  });
  const users = await c.store.findUsersByIds(members.map((m) => m.userId));
  const invitations = await c.store.listInvitations({
    organizationId: organization.id
  });
  const teams = await c.store.listTeams(organization.id);
  return {
    ...organizationJson(organization),
    members: members.map((m) => memberWithUserJson(m, users.get(m.userId))),
    invitations: invitations.map(invitationJson),
    teams: teams.map(teamJson)
  };
}

export async function updateOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const data = obj(body, 'data');
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('ORGANIZATION_NOT_FOUND');
  const member = await membership(c, organizationId, current.user.id, () =>
    badRequest('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  await requirePermission(
    c,
    member,
    { organization: ['update'] },
    'YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_ORGANIZATION'
  );
  const patch: Partial<OrganizationRow> = {};
  for (const field of ['name', 'slug', 'logo', ...ORG_FIELDS] as const) {
    const value = optStr(data, field);
    if (value !== undefined) patch[field] = value;
  }
  assertStatus(patch.status);
  const metadata = optObject(data, 'metadata');
  if (metadata !== undefined) patch.metadata = metadata;
  if (typeof patch.slug === 'string') {
    const existing = await c.store.findOrganizationBySlug(patch.slug);
    if (existing && existing.id !== organizationId)
      throw badRequest('ORGANIZATION_SLUG_ALREADY_TAKEN');
  }
  const updated = await c.store.updateOrganization(organizationId, patch);
  if (!updated) throw badRequest('ORGANIZATION_NOT_FOUND');
  return organizationJson(updated);
}

export async function deleteOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = str(c.req.body, 'organizationId');
  if (!organizationId) throw badRequest('ORGANIZATION_NOT_FOUND');
  const member = await membership(c, organizationId, current.user.id, () =>
    badRequest('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  await requirePermission(
    c,
    member,
    { organization: ['delete'] },
    'YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_ORGANIZATION'
  );
  const organization = await c.store.findOrganizationById(organizationId);
  if (!organization) throw badRequest('ORGANIZATION_NOT_FOUND');
  await c.store.deleteOrganization(organizationId);
  if (current.session.activeOrganizationId === organizationId)
    await setActive(c, current, { activeOrganizationId: null });
  return organizationJson(organization);
}

async function countOwners(c: AuthContext, organizationId: string) {
  return c.store.countMembersWithRole(organizationId, OWNER);
}

export async function leaveOrganization(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = str(c.req.body, 'organizationId');
  const member = await membership(c, organizationId, current.user.id);
  if (
    parseRoles(member.role).includes(OWNER) &&
    (await countOwners(c, organizationId)) <= 1
  )
    throw badRequest('YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER');
  await c.store.deleteMember(member.id);
  await c.store.removeUserFromOrganizationTeams(
    organizationId,
    current.user.id
  );
  if (current.session.activeOrganizationId === organizationId)
    await setActive(c, current, { activeOrganizationId: null });
  return memberWithUserJson(member, current.user);
}

export async function getActiveMember(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = current.session.activeOrganizationId;
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const member = await membership(c, organizationId, current.user.id);
  return memberWithUserJson(member, current.user);
}

export async function getActiveMemberRole(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = orgIdOf(current, c.req.query.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const self = await membership(c, organizationId, current.user.id, () =>
    forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  const userId = c.req.query.userId;
  if (!userId || userId === current.user.id) return { role: self.role };
  const member = await membership(c, organizationId, userId);
  return { role: member.role };
}

export async function listMembers(c: AuthContext) {
  const current = await c.requireSession();
  const q = c.req.query;
  let organizationId = orgIdOf(current, q.organizationId);
  if (q.organizationSlug) {
    const bySlug = await c.store.findOrganizationBySlug(q.organizationSlug);
    if (!bySlug) throw badRequest('ORGANIZATION_NOT_FOUND');
    organizationId = bySlug.id;
  }
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  await membership(c, organizationId, current.user.id, () =>
    forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  const num = (value: string | undefined) =>
    value !== undefined && /^\d+$/.test(value) ? Number(value) : undefined;
  const { members, total } = await c.store.listMembers(organizationId, {
    limit: num(q.limit) ?? MEMBERSHIP_LIMIT,
    offset: num(q.offset),
    sortBy: q.sortBy,
    sortDirection: q.sortDirection === 'desc' ? 'desc' : 'asc',
    filter: q.filterField
      ? {
          field: q.filterField,
          value: q.filterValue,
          operator: q.filterOperator ?? 'eq'
        }
      : undefined
  });
  const users = await c.store.findUsersByIds(members.map((m) => m.userId));
  return {
    members: members.map((m) => memberWithUserJson(m, users.get(m.userId))),
    total
  };
}

export async function removeMember(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const memberIdOrEmail = str(body, 'memberIdOrEmail');
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const caller = await membership(c, organizationId, current.user.id);
  let target: MemberRow | null = null;
  if (memberIdOrEmail.includes('@')) {
    const user = await c.store.findUserByEmail(memberIdOrEmail);
    if (user) target = await c.store.findMember(organizationId, user.id);
  } else {
    const byId = await c.store.findMemberById(memberIdOrEmail);
    if (byId?.organizationId === organizationId) target = byId;
  }
  if (!target) throw badRequest('MEMBER_NOT_FOUND');
  const targetIsOwner = parseRoles(target.role).includes(OWNER);
  if (targetIsOwner) {
    if (!parseRoles(caller.role).includes(OWNER))
      throw forbidden('YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_MEMBER');
    if ((await countOwners(c, organizationId)) <= 1)
      throw badRequest('YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER');
  }
  await requirePermission(
    c,
    caller,
    { member: ['delete'] },
    'YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_MEMBER'
  );
  await c.store.deleteMember(target.id);
  await c.store.removeUserFromOrganizationTeams(organizationId, target.userId);
  if (
    target.userId === current.user.id &&
    current.session.activeOrganizationId === organizationId
  )
    await setActive(c, current, { activeOrganizationId: null });
  const user = await c.store.findUserById(target.userId);
  return { member: memberWithUserJson(target, user ?? undefined) };
}

export async function updateMemberRole(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const memberId = str(body, 'memberId');
  const roles = roleInput(body);
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const caller = await membership(c, organizationId, current.user.id);
  await assertRolesExist(c, organizationId, roles);
  const target = await c.store.findMemberById(memberId);
  if (!target || target.organizationId !== organizationId)
    throw badRequest('MEMBER_NOT_FOUND');
  const callerIsOwner = parseRoles(caller.role).includes(OWNER);
  const targetIsOwner = parseRoles(target.role).includes(OWNER);
  if ((targetIsOwner || roles.includes(OWNER)) && !callerIsOwner)
    throw forbidden('YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER');
  await requirePermission(
    c,
    caller,
    { member: ['update'] },
    'YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER'
  );
  if (
    targetIsOwner &&
    !roles.includes(OWNER) &&
    (await countOwners(c, organizationId)) <= 1
  )
    throw new AuthError(
      400,
      'YOU_CANNOT_LEAVE_THE_ORGANIZATION_WITHOUT_AN_OWNER',
      'You cannot leave the organization without an owner'
    );
  const updated = await c.store.updateMemberRole(target.id, roles.join(','));
  if (!updated) throw badRequest('MEMBER_NOT_FOUND');
  return memberJson(updated);
}

export async function hasPermission(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const field = body.permissions !== undefined ? 'permissions' : 'permission';
  const permissions = permissionInput(body, field);
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const member = await membership(c, organizationId, current.user.id, () =>
    forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  return { error: null, success: await can(c, member, permissions) };
}

// ------------------------------------------------------------------ invitations

const isLive = (i: InvitationRow) =>
  i.status === 'pending' && i.expiresAt.getTime() > Date.now();

export async function inviteMember(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const email = emailField(body);
  const roles = roleInput(body);
  const resend = optBool(body, 'resend') ?? false;
  const teamIdInput = optStr(body, 'teamId');
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('ORGANIZATION_NOT_FOUND');
  const organization = await c.store.findOrganizationById(organizationId);
  if (!organization) throw badRequest('ORGANIZATION_NOT_FOUND');
  const caller = await membership(c, organizationId, current.user.id);
  await requirePermission(
    c,
    caller,
    { invitation: ['create'] },
    'YOU_ARE_NOT_ALLOWED_TO_INVITE_USERS_TO_THIS_ORGANIZATION'
  );
  await assertRolesExist(c, organizationId, roles);
  if (roles.includes(OWNER) && !parseRoles(caller.role).includes(OWNER))
    throw new AuthError(
      403,
      'YOU_ARE_NOT_ALLOWED_TO_INVITE_USER_WITH_THIS_ROLE',
      'You are not allowed to invite a user with this role'
    );
  const existingUser = await c.store.findUserByEmail(email);
  if (
    existingUser &&
    (await c.store.findMember(organizationId, existingUser.id))
  )
    throw badRequest('USER_IS_ALREADY_A_MEMBER_OF_THIS_ORGANIZATION');
  const pending = (
    await c.store.listInvitations({ organizationId, email, status: 'pending' })
  ).filter(isLive);
  const expiresAt = new Date(Date.now() + INVITATION_EXPIRES_IN_SECONDS * 1000);
  if (pending.length) {
    if (!resend)
      throw badRequest('USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION');
    const renewed = await c.store.updateInvitation(pending[0].id, {
      expiresAt
    });
    return invitationJson(renewed ?? pending[0]);
  }
  const allPending = (
    await c.store.listInvitations({ organizationId, status: 'pending' })
  ).filter(isLive);
  if (allPending.length >= INVITATION_LIMIT)
    throw forbidden('INVITATION_LIMIT_REACHED');
  let teamId: string | null = null;
  if (teamIdInput) {
    for (const id of teamIdInput.split(',').map((t) => t.trim())) {
      const team = await c.store.findTeam(id);
      if (!team || team.organizationId !== organizationId)
        throw badRequest('TEAM_NOT_FOUND');
    }
    teamId = teamIdInput;
  }
  const invitation = await c.store.createInvitation({
    organizationId,
    email,
    role: roles.join(','),
    teamId,
    status: 'pending',
    inviterId: current.user.id,
    expiresAt
  });
  return invitationJson(invitation);
}

export async function listInvitations(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = orgIdOf(current, c.req.query.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  await membership(c, organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_LIST_INVITATIONS')
  );
  return (await c.store.listInvitations({ organizationId })).map(
    invitationJson
  );
}

export async function listUserInvitations(c: AuthContext) {
  const { user } = await c.requireSession();
  if (!user.emailVerified)
    throw forbidden('EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION');
  const invitations = (
    await c.store.listInvitations({ email: user.email, status: 'pending' })
  ).filter(isLive);
  const out = [];
  for (const invitation of invitations) {
    const organization = await c.store.findOrganizationById(
      invitation.organizationId
    );
    out.push({
      ...invitationJson(invitation),
      organizationName: organization?.name ?? null
    });
  }
  return out;
}

async function recipientInvitation(
  c: AuthContext,
  current: CurrentSession,
  id: string,
  unverified: ErrorCode
) {
  const invitation = await c.store.findInvitation(id);
  if (!invitation || !isLive(invitation))
    throw badRequest('INVITATION_NOT_FOUND');
  if (invitation.email.toLowerCase() !== current.user.email.toLowerCase())
    throw forbidden('YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION');
  if (!current.user.emailVerified) throw forbidden(unverified);
  return invitation;
}

export async function getInvitation(c: AuthContext) {
  const current = await c.requireSession();
  const id = c.req.query.id;
  if (!id)
    throw new AuthError(
      400,
      'VALIDATION_ERROR',
      '[query.id] Invalid input: expected string, received undefined'
    );
  const invitation = await recipientInvitation(
    c,
    current,
    id,
    'EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION'
  );
  const organization = await c.store.findOrganizationById(
    invitation.organizationId
  );
  if (!organization) throw badRequest('ORGANIZATION_NOT_FOUND');
  const inviter = await c.store.findUserById(invitation.inviterId);
  return {
    ...invitationJson(invitation),
    organizationName: organization.name,
    organizationSlug: organization.slug,
    inviterEmail: inviter?.email ?? null
  };
}

export async function acceptInvitation(c: AuthContext) {
  const current = await c.requireSession();
  const invitation = await recipientInvitation(
    c,
    current,
    str(c.req.body, 'invitationId'),
    'EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION'
  );
  if (
    (await c.store.countMembers(invitation.organizationId)) >= MEMBERSHIP_LIMIT
  )
    throw forbidden('ORGANIZATION_MEMBERSHIP_LIMIT_REACHED');
  const accepted = await c.store.updateInvitation(invitation.id, {
    status: 'accepted'
  });
  let member = await c.store.findMember(
    invitation.organizationId,
    current.user.id
  );
  member ??= await c.store.createMember({
    organizationId: invitation.organizationId,
    userId: current.user.id,
    role: invitation.role
  });
  if (invitation.teamId)
    for (const teamId of invitation.teamId.split(',').map((t) => t.trim()))
      if (await c.store.findTeam(teamId))
        await c.store.addTeamMember(teamId, current.user.id);
  await setActive(c, current, {
    activeOrganizationId: invitation.organizationId
  });
  return {
    invitation: invitationJson(accepted ?? invitation),
    member: memberJson(member)
  };
}

export async function rejectInvitation(c: AuthContext) {
  const current = await c.requireSession();
  const invitation = await recipientInvitation(
    c,
    current,
    str(c.req.body, 'invitationId'),
    'EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION'
  );
  const rejected = await c.store.updateInvitation(invitation.id, {
    status: 'rejected'
  });
  return { invitation: invitationJson(rejected ?? invitation), member: null };
}

export async function cancelInvitation(c: AuthContext) {
  const current = await c.requireSession();
  const invitation = await c.store.findInvitation(
    str(c.req.body, 'invitationId')
  );
  if (!invitation) throw badRequest('INVITATION_NOT_FOUND');
  const caller = await membership(
    c,
    invitation.organizationId,
    current.user.id
  );
  await requirePermission(
    c,
    caller,
    { invitation: ['cancel'] },
    'YOU_ARE_NOT_ALLOWED_TO_CANCEL_THIS_INVITATION'
  );
  const canceled = await c.store.updateInvitation(invitation.id, {
    status: 'canceled'
  });
  return invitationJson(canceled ?? invitation);
}

// ------------------------------------------------------------------ teams

export async function createTeam(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const name = str(body, 'name');
  const organizationId = orgIdOf(current, body.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const caller = await membership(c, organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION')
  );
  await requirePermission(
    c,
    caller,
    { team: ['create'] },
    'YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION'
  );
  return teamJson(await c.store.createTeam(organizationId, name));
}

export async function listTeams(c: AuthContext) {
  const current = await c.requireSession();
  const organizationId = orgIdOf(current, c.req.query.organizationId);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  await membership(c, organizationId, current.user.id, () =>
    forbidden('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION')
  );
  return (await c.store.listTeams(organizationId)).map(teamJson);
}

export async function updateTeam(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const teamId = str(body, 'teamId');
  const data = obj(body, 'data');
  const team = await c.store.findTeam(teamId);
  if (!team) throw badRequest('TEAM_NOT_FOUND');
  const caller = await membership(c, team.organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_TEAM')
  );
  await requirePermission(
    c,
    caller,
    { team: ['update'] },
    'YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_TEAM'
  );
  const name = optStr(data, 'name');
  const updated =
    name === undefined ? team : await c.store.updateTeam(team.id, name);
  return teamJson(updated ?? team);
}

export async function removeTeam(c: AuthContext) {
  const current = await c.requireSession();
  const body = c.req.body;
  const teamId = str(body, 'teamId');
  const team = await c.store.findTeam(teamId);
  const organizationId =
    orgIdOf(current, body.organizationId) ?? team?.organizationId;
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const caller = await membership(c, organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_DELETE_TEAMS_IN_THIS_ORGANIZATION')
  );
  await requirePermission(
    c,
    caller,
    { team: ['delete'] },
    'YOU_ARE_NOT_ALLOWED_TO_DELETE_TEAMS_IN_THIS_ORGANIZATION'
  );
  if (!team || team.organizationId !== organizationId)
    throw badRequest('TEAM_NOT_FOUND');
  if ((await c.store.listTeams(organizationId)).length <= 1)
    throw new AuthError(
      400,
      'UNABLE_TO_REMOVE_LAST_TEAM',
      'Unable to remove last team'
    );
  await c.store.deleteTeam(team.id);
  return { message: 'Team removed successfully.' };
}

export async function setActiveTeam(c: AuthContext) {
  const current = await c.requireSession();
  const teamId = optNullableStr(c.req.body, 'teamId');
  if (teamId === null || teamId === undefined) {
    if (current.session.activeTeamId)
      await setActive(c, current, { activeTeamId: null });
    return null;
  }
  const team = await c.store.findTeam(teamId);
  if (!team) throw badRequest('TEAM_NOT_FOUND');
  if (!(await c.store.findTeamMember(team.id, current.user.id)))
    throw forbidden('USER_IS_NOT_A_MEMBER_OF_THE_TEAM');
  await setActive(c, current, { activeTeamId: team.id });
  return teamJson(team);
}

export async function listUserTeams(c: AuthContext) {
  const { user } = await c.requireSession();
  return (await c.store.listUserTeams(user.id)).map(teamJson);
}

export async function listTeamMembers(c: AuthContext) {
  const current = await c.requireSession();
  const teamId = c.req.query.teamId || current.session.activeTeamId;
  if (!teamId)
    throw new AuthError(
      400,
      'YOU_DO_NOT_HAVE_AN_ACTIVE_TEAM',
      'You do not have an active team'
    );
  if (!(await c.store.findTeamMember(teamId, current.user.id)))
    throw badRequest('USER_IS_NOT_A_MEMBER_OF_THE_TEAM');
  return (await c.store.listTeamMembers(teamId)).map(teamMemberJson);
}

async function teamInCallerOrg(c: AuthContext, current: CurrentSession) {
  const body = c.req.body;
  const teamId = str(body, 'teamId');
  const userId = str(body, 'userId');
  const team = await c.store.findTeam(teamId);
  const organizationId =
    orgIdOf(current, body.organizationId) ?? team?.organizationId;
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  return { teamId, userId, team, organizationId };
}

export async function addTeamMember(c: AuthContext) {
  const current = await c.requireSession();
  const { userId, team, organizationId } = await teamInCallerOrg(c, current);
  const caller = await membership(c, organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_CREATE_A_NEW_TEAM_MEMBER')
  );
  await requirePermission(
    c,
    caller,
    { team: ['update'] },
    'YOU_ARE_NOT_ALLOWED_TO_CREATE_A_NEW_TEAM_MEMBER'
  );
  if (!(await c.store.findMember(organizationId, userId)))
    throw badRequest('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION');
  if (!team || team.organizationId !== organizationId)
    throw badRequest('TEAM_NOT_FOUND');
  return teamMemberJson(await c.store.addTeamMember(team.id, userId));
}

export async function removeTeamMember(c: AuthContext) {
  const current = await c.requireSession();
  const { userId, team, organizationId } = await teamInCallerOrg(c, current);
  const caller = await membership(c, organizationId, current.user.id, () =>
    forbidden('YOU_ARE_NOT_ALLOWED_TO_REMOVE_A_TEAM_MEMBER')
  );
  await requirePermission(
    c,
    caller,
    { team: ['update'] },
    'YOU_ARE_NOT_ALLOWED_TO_REMOVE_A_TEAM_MEMBER'
  );
  if (!(await c.store.findMember(organizationId, userId)))
    throw badRequest('USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION');
  if (!team || team.organizationId !== organizationId)
    throw badRequest('TEAM_NOT_FOUND');
  await c.store.removeTeamMember(team.id, userId);
  return { message: 'Team member removed successfully.' };
}

// ------------------------------------------------------------------ dynamic roles

async function roleCaller(
  c: AuthContext,
  input: unknown,
  action: string,
  denied: ErrorCode
) {
  const current = await c.requireSession();
  const organizationId = orgIdOf(current, input);
  if (!organizationId) throw badRequest('NO_ACTIVE_ORGANIZATION');
  const caller = await membership(c, organizationId, current.user.id, () =>
    forbidden(denied)
  );
  await requirePermission(c, caller, { ac: [action] }, denied);
  return { organizationId, caller };
}

function assertValidPermission(permission: Record<string, string[]>) {
  if (invalidResources(permission).length) throw badRequest('INVALID_RESOURCE');
}

export async function createRole(c: AuthContext) {
  const body = c.req.body;
  const role = str(body, 'role');
  const permission = permissionInput(body, 'permission');
  const { organizationId, caller } = await roleCaller(
    c,
    body.organizationId,
    'create',
    'YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE'
  );
  assertValidPermission(permission);
  if (isBuiltInRole(role) || (await c.store.findRole(organizationId, { role })))
    throw badRequest('ROLE_NAME_IS_ALREADY_TAKEN');
  // A member can only grant what they hold.
  if (!(await can(c, caller, permission)))
    throw forbidden('YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE');
  const created = await c.store.createRole(organizationId, role, permission);
  return { success: true, roleData: roleJson(created), statements: permission };
}

export async function listRoles(c: AuthContext) {
  const { organizationId } = await roleCaller(
    c,
    c.req.query.organizationId,
    'read',
    'YOU_ARE_NOT_ALLOWED_TO_LIST_A_ROLE'
  );
  return (await c.store.listRoles(organizationId)).map(roleJson);
}

async function roleByNameOrId(
  c: AuthContext,
  organizationId: string,
  source: Record<string, unknown>
) {
  const roleName =
    typeof source.roleName === 'string' ? source.roleName : undefined;
  const roleId = typeof source.roleId === 'string' ? source.roleId : undefined;
  if (!roleName && !roleId) throw badRequest('ROLE_NOT_FOUND');
  const role = await c.store.findRole(organizationId, {
    role: roleName,
    id: roleId
  });
  if (!role) throw roleNotFound(roleName ?? roleId ?? '');
  return role;
}

export async function getRole(c: AuthContext) {
  const { organizationId } = await roleCaller(
    c,
    c.req.query.organizationId,
    'read',
    'YOU_ARE_NOT_ALLOWED_TO_GET_A_ROLE'
  );
  return roleJson(await roleByNameOrId(c, organizationId, c.req.query));
}

export async function updateRole(c: AuthContext) {
  const body = c.req.body;
  const data = obj(body, 'data');
  const { organizationId, caller } = await roleCaller(
    c,
    body.organizationId,
    'update',
    'YOU_ARE_NOT_ALLOWED_TO_UPDATE_A_ROLE'
  );
  const role = await roleByNameOrId(c, organizationId, body);
  const patch: { role?: string; permission?: Record<string, string[]> } = {};
  if (data.permission !== undefined) {
    patch.permission = permissionInput(data, 'permission');
    assertValidPermission(patch.permission);
    if (!(await can(c, caller, patch.permission)))
      throw forbidden('YOU_ARE_NOT_ALLOWED_TO_UPDATE_A_ROLE');
  }
  const rename = optStr(data, 'roleName');
  if (rename !== undefined && rename !== role.role) {
    if (
      isBuiltInRole(rename) ||
      (await c.store.findRole(organizationId, { role: rename }))
    )
      throw badRequest('ROLE_NAME_IS_ALREADY_TAKEN');
    patch.role = rename;
  }
  const updated = await c.store.updateRole(role.id, patch);
  return { success: true, roleData: roleJson(updated ?? role) };
}

export async function deleteRole(c: AuthContext) {
  const body = c.req.body;
  const { organizationId } = await roleCaller(
    c,
    body.organizationId,
    'delete',
    'YOU_ARE_NOT_ALLOWED_TO_DELETE_A_ROLE'
  );
  if (typeof body.roleName === 'string' && isBuiltInRole(body.roleName))
    throw new AuthError(
      400,
      'CANNOT_DELETE_A_PRE_DEFINED_ROLE',
      'Cannot delete a pre-defined role'
    );
  const role = await roleByNameOrId(c, organizationId, body);
  if ((await c.store.countMembersWithRole(organizationId, role.role)) > 0)
    throw badRequest('ROLE_IS_ASSIGNED_TO_MEMBERS');
  await c.store.deleteRole(role.id);
  return { success: true };
}

/** For the surfacing routes: built-in role statements by name. */
export const builtInRoleStatements = BUILT_IN_ROLES;
