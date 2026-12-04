/**
 * Persistence for the auth API over MikroORM (plan/IAM-BASE-FIPS-AUTH.md
 * section 10). Encrypted columns (credential.passwordHash, session.token,
 * signing_key.privateKey) are written through the unit of work so the
 * framework field encryptor seals them; everything else may use native
 * statements.
 */
import { isCompliantField } from '@forklaunch/core/persistence';
import type { EntityManager } from '@mikro-orm/core';
import { v4 as uuid } from 'uuid';
import {
  AuthSession,
  Credential,
  ExternalIdentity,
  Invitation,
  Member,
  OAuthState,
  Organization,
  OrganizationRole,
  ResetToken,
  SigningKey,
  Team,
  TeamMember,
  User
} from '../../persistence/entities';
import { sha256Hex } from './crypto/random';

// The entity schemas are typed by the compliance builder; the store works on
// plain rows and keeps the casts in one place.
type Em = EntityManager & {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  [key: string]: any;
};
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type AnyRow = Record<string, any>;

export interface UserRow {
  id: string;
  email: string;
  name: string;
  image: string | null;
  emailVerified: boolean;
  firstName: string;
  lastName: string;
  phoneNumber: string | null;
  createdAt: Date;
  updatedAt: Date;
}

export interface SessionRow {
  id: string;
  token: string;
  userId: string;
  expiresAt: Date;
  ipAddress: string | null;
  userAgent: string | null;
  activeOrganizationId: string | null;
  activeTeamId: string | null;
  dontRemember: boolean;
  createdAt: Date;
  updatedAt: Date;
}

export interface OrganizationRow {
  id: string;
  name: string;
  slug: string | null;
  logo: string | null;
  metadata: unknown;
  domain: string | null;
  subscription: string;
  status: string;
  createdAt: Date;
  updatedAt: Date;
}

export interface MemberRow {
  id: string;
  organizationId: string;
  userId: string;
  role: string;
  createdAt: Date;
}

export interface InvitationRow {
  id: string;
  organizationId: string;
  email: string;
  role: string;
  teamId: string | null;
  status: string;
  inviterId: string;
  expiresAt: Date;
  createdAt: Date;
}

export interface TeamRow {
  id: string;
  name: string;
  organizationId: string;
  createdAt: Date;
  updatedAt: Date;
}

export interface TeamMemberRow {
  id: string;
  teamId: string;
  userId: string;
  createdAt: Date;
}

export interface OrganizationRoleRow {
  id: string;
  organizationId: string;
  role: string;
  permission: Record<string, string[]>;
  createdAt: Date;
  updatedAt: Date;
}

export interface SigningKeyRow {
  id: string;
  alg: string;
  crv: string | null;
  publicJwk: Record<string, unknown>;
  privateKey: string | null;
  createdAt: Date;
  retiredAt: Date | null;
  expiresAt: Date | null;
}

/** Plaintext of a compliance-encrypted field (a CompliantField once hydrated). */
const plain = <T>(value: unknown): T =>
  (isCompliantField(value) ? value.deanon : value) as T;

const toUser = (u: AnyRow): UserRow => ({
  id: u.id,
  email: u.email,
  name: u.name ?? '',
  image: u.image ?? null,
  emailVerified: Boolean(u.emailVerified),
  firstName: u.firstName,
  lastName: u.lastName,
  phoneNumber: u.phoneNumber ?? null,
  createdAt: u.createdAt,
  updatedAt: u.updatedAt
});

const toSession = (s: AnyRow): SessionRow => ({
  id: s.id,
  token: plain<string>(s.token),
  userId: s.userId,
  expiresAt: s.expiresAt,
  ipAddress: s.ipAddress ?? null,
  userAgent: s.userAgent ?? null,
  activeOrganizationId: s.activeOrganizationId ?? null,
  activeTeamId: s.activeTeamId ?? null,
  dontRemember: Boolean(s.dontRemember),
  createdAt: s.createdAt,
  updatedAt: s.updatedAt
});

const toOrganization = (o: AnyRow): OrganizationRow => ({
  id: o.id,
  name: o.name,
  slug: o.slug ?? null,
  logo: o.logoUrl ?? null,
  metadata: o.metadata ?? null,
  domain: o.domain ?? null,
  subscription: o.subscription,
  status: o.status,
  createdAt: o.createdAt,
  updatedAt: o.updatedAt
});

const pick = <T>(row: AnyRow, keys: (keyof T)[]): T =>
  Object.fromEntries(keys.map((k) => [k, row[k as string] ?? null])) as T;

const MEMBER_KEYS: (keyof MemberRow)[] = [
  'id',
  'organizationId',
  'userId',
  'role',
  'createdAt'
];
const INVITATION_KEYS: (keyof InvitationRow)[] = [
  'id',
  'organizationId',
  'email',
  'role',
  'teamId',
  'status',
  'inviterId',
  'expiresAt',
  'createdAt'
];
const TEAM_KEYS: (keyof TeamRow)[] = [
  'id',
  'name',
  'organizationId',
  'createdAt',
  'updatedAt'
];
const TEAM_MEMBER_KEYS: (keyof TeamMemberRow)[] = [
  'id',
  'teamId',
  'userId',
  'createdAt'
];
const ROLE_KEYS: (keyof OrganizationRoleRow)[] = [
  'id',
  'organizationId',
  'role',
  'permission',
  'createdAt',
  'updatedAt'
];

export class AuthStore {
  private readonly em: Em;

  constructor(em: EntityManager) {
    this.em = em as Em;
  }

  /** A fresh fork so reads never see a stale identity map. */
  private fork(): Em {
    return this.em.fork({ clear: true }) as Em;
  }

  // ------------------------------------------------------------ users

  async findUserByEmail(email: string): Promise<UserRow | null> {
    const u = await this.fork().findOne(User, {
      email: email.trim().toLowerCase()
    });
    return u ? toUser(u) : null;
  }

  async findUserById(id: string): Promise<UserRow | null> {
    const u = await this.fork().findOne(User, { id });
    return u ? toUser(u) : null;
  }

  async findUsersByIds(ids: string[]): Promise<Map<string, UserRow>> {
    if (ids.length === 0) return new Map();
    const users = await this.fork().find(User, { id: { $in: ids } });
    return new Map(users.map((u: AnyRow) => [u.id, toUser(u)]));
  }

  async createUser(data: {
    email: string;
    name: string;
    firstName: string;
    lastName: string;
    image?: string | null;
    phoneNumber?: string | null;
    emailVerified?: boolean;
  }): Promise<UserRow> {
    const now = new Date();
    const row = {
      id: uuid(),
      email: data.email.trim().toLowerCase(),
      name: data.name,
      firstName: data.firstName,
      lastName: data.lastName,
      image: data.image ?? null,
      phoneNumber: data.phoneNumber ?? null,
      emailVerified: data.emailVerified ?? false,
      providerFields: null,
      createdAt: now,
      updatedAt: now
    };
    const em = this.fork();
    em.create(User, row);
    await em.flush();
    return toUser(row);
  }

  async updateUser(
    id: string,
    data: Partial<UserRow>
  ): Promise<UserRow | null> {
    const em = this.fork();
    const u = await em.findOne(User, { id });
    if (!u) return null;
    em.assign(u, { ...data, updatedAt: new Date() });
    await em.flush();
    return toUser(u);
  }

  async markEmailVerified(email: string): Promise<boolean> {
    const updated = await this.fork().nativeUpdate(
      User,
      { email: email.trim().toLowerCase() },
      { emailVerified: true, updatedAt: new Date() }
    );
    return updated > 0;
  }

  // ------------------------------------------------------------ credentials

  async findPasswordHash(userId: string): Promise<string | null> {
    const c = await this.fork().findOne(Credential, { userId });
    return c ? plain<string>(c.passwordHash) : null;
  }

  async setPasswordHash(userId: string, passwordHash: string): Promise<void> {
    const em = this.fork();
    const existing = await em.findOne(Credential, { userId });
    const now = new Date();
    if (existing) em.assign(existing, { passwordHash, updatedAt: now });
    else
      em.create(Credential, {
        userId,
        passwordHash,
        createdAt: now,
        updatedAt: now
      });
    await em.flush();
  }

  // ------------------------------------------------------------ external identities

  async findExternalIdentity(issuer: string, subject: string) {
    return (await this.fork().findOne(ExternalIdentity, {
      issuer,
      subject
    })) as AnyRow | null;
  }

  async linkExternalIdentity(data: {
    issuer: string;
    subject: string;
    userId: string;
    providerId: string;
    scope: string | null;
  }) {
    const now = new Date();
    await this.fork().insert(ExternalIdentity, {
      ...data,
      createdAt: now,
      updatedAt: now
    });
  }

  // ------------------------------------------------------------ sessions

  async createSession(data: {
    token: string;
    userId: string;
    expiresAt: Date;
    ipAddress: string | null;
    userAgent: string | null;
    dontRemember: boolean;
    activeOrganizationId?: string | null;
    activeTeamId?: string | null;
  }): Promise<SessionRow> {
    const now = new Date();
    const row = {
      id: uuid(),
      tokenHash: sha256Hex(data.token),
      token: data.token,
      userId: data.userId,
      expiresAt: data.expiresAt,
      ipAddress: data.ipAddress,
      userAgent: data.userAgent,
      activeOrganizationId: data.activeOrganizationId ?? null,
      activeTeamId: data.activeTeamId ?? null,
      dontRemember: data.dontRemember,
      createdAt: now,
      updatedAt: now
    };
    const em = this.fork();
    em.create(AuthSession, row);
    await em.flush();
    return toSession(row);
  }

  async findSessionByToken(token: string): Promise<SessionRow | null> {
    const s = await this.fork().findOne(AuthSession, {
      tokenHash: sha256Hex(token)
    });
    return s ? toSession(s) : null;
  }

  async listSessions(userId: string): Promise<SessionRow[]> {
    const rows = await this.fork().find(
      AuthSession,
      { userId, expiresAt: { $gt: new Date() } },
      { orderBy: { createdAt: 'asc' } }
    );
    return rows.map(toSession);
  }

  async updateSession(
    id: string,
    data: Partial<
      Pick<SessionRow, 'expiresAt' | 'activeOrganizationId' | 'activeTeamId'>
    >
  ): Promise<SessionRow | null> {
    const em = this.fork();
    const s = await em.findOne(AuthSession, { id });
    if (!s) return null;
    em.assign(s, { ...data, updatedAt: new Date() });
    await em.flush();
    return toSession(s);
  }

  async deleteSessionById(id: string) {
    await this.fork().nativeDelete(AuthSession, { id });
  }

  async deleteSessionByToken(token: string, userId?: string) {
    await this.fork().nativeDelete(AuthSession, {
      tokenHash: sha256Hex(token),
      ...(userId ? { userId } : {})
    });
  }

  async deleteUserSessions(userId: string, exceptId?: string) {
    await this.fork().nativeDelete(AuthSession, {
      userId,
      ...(exceptId ? { id: { $ne: exceptId } } : {})
    });
  }

  async clearActiveOrganization(sessionId: string) {
    await this.fork().nativeUpdate(
      AuthSession,
      { id: sessionId },
      { activeOrganizationId: null, updatedAt: new Date() }
    );
  }

  // ------------------------------------------------------------ organizations

  async findOrganizationById(id: string): Promise<OrganizationRow | null> {
    const o = await this.fork().findOne(Organization, { id });
    return o ? toOrganization(o) : null;
  }

  async findOrganizationBySlug(slug: string): Promise<OrganizationRow | null> {
    const o = await this.fork().findOne(Organization, { slug });
    return o ? toOrganization(o) : null;
  }

  async createOrganization(data: {
    name: string;
    slug: string;
    logo: string | null;
    metadata: unknown;
    domain: string | null;
    subscription: string;
    status: string;
  }): Promise<OrganizationRow> {
    const now = new Date();
    const row = {
      id: uuid(),
      name: data.name,
      slug: data.slug,
      logoUrl: data.logo,
      metadata: (data.metadata as Record<string, unknown> | null) ?? null,
      providerFields: null,
      domain: data.domain,
      subscription: data.subscription,
      status: data.status,
      createdAt: now,
      updatedAt: now
    };
    await this.fork().insert(Organization, row as never);
    return toOrganization(row);
  }

  async updateOrganization(
    id: string,
    data: Partial<Omit<OrganizationRow, 'id' | 'createdAt' | 'updatedAt'>>
  ): Promise<OrganizationRow | null> {
    const { logo, ...rest } = data;
    const patch: AnyRow = { ...rest, updatedAt: new Date() };
    if (logo !== undefined) patch.logoUrl = logo;
    await this.fork().nativeUpdate(Organization, { id }, patch);
    return this.findOrganizationById(id);
  }

  async deleteOrganization(id: string) {
    const em = this.fork();
    const teams = await em.find(Team, { organizationId: id });
    const teamIds = teams.map((t: AnyRow) => t.id);
    if (teamIds.length)
      await em.nativeDelete(TeamMember, { teamId: { $in: teamIds } });
    await em.nativeDelete(Team, { organizationId: id });
    await em.nativeDelete(Member, { organizationId: id });
    await em.nativeDelete(Invitation, { organizationId: id });
    await em.nativeDelete(OrganizationRole, { organizationId: id });
    await em.nativeDelete(Organization, { id });
  }

  async listOrganizationsForUser(userId: string): Promise<OrganizationRow[]> {
    const em = this.fork();
    const members = await em.find(Member, { userId });
    if (!members.length) return [];
    const orgs = await em.find(
      Organization,
      { id: { $in: members.map((m: AnyRow) => m.organizationId) } },
      { orderBy: { createdAt: 'asc' } }
    );
    return orgs.map(toOrganization);
  }

  // ------------------------------------------------------------ members

  async findMember(
    organizationId: string,
    userId: string
  ): Promise<MemberRow | null> {
    const m = await this.fork().findOne(Member, { organizationId, userId });
    return m ? pick<MemberRow>(m, MEMBER_KEYS) : null;
  }

  async findMemberById(id: string): Promise<MemberRow | null> {
    const m = await this.fork().findOne(Member, { id });
    return m ? pick<MemberRow>(m, MEMBER_KEYS) : null;
  }

  async listMembers(
    organizationId: string,
    options: {
      limit?: number;
      offset?: number;
      sortBy?: string;
      sortDirection?: 'asc' | 'desc';
      filter?: { field: string; value: unknown; operator: string };
    } = {}
  ): Promise<{ members: MemberRow[]; total: number }> {
    const em = this.fork();
    const where: AnyRow = { organizationId };
    if (options.filter && MEMBER_KEYS.includes(options.filter.field as never)) {
      const { field, value, operator } = options.filter;
      const ops: Record<string, string> = {
        eq: '$eq',
        ne: '$ne',
        lt: '$lt',
        lte: '$lte',
        gt: '$gt',
        gte: '$gte',
        in: '$in',
        contains: '$like'
      };
      const op = ops[operator] ?? '$eq';
      where[field] =
        op === '$like' ? { $like: `%${String(value)}%` } : { [op]: value };
    }
    const sortBy =
      options.sortBy && MEMBER_KEYS.includes(options.sortBy as never)
        ? options.sortBy
        : 'createdAt';
    const [rows, total] = await em.findAndCount(Member, where, {
      limit: options.limit,
      offset: options.offset,
      orderBy: { [sortBy]: options.sortDirection ?? 'asc' }
    });
    return {
      members: rows.map((m: AnyRow) => pick<MemberRow>(m, MEMBER_KEYS)),
      total
    };
  }

  async countMembers(organizationId: string) {
    return this.fork().count(Member, { organizationId });
  }

  async countMembersWithRole(organizationId: string, role: string) {
    const members = await this.fork().find(Member, { organizationId });
    return members.filter((m: AnyRow) =>
      String(m.role)
        .split(',')
        .map((r) => r.trim())
        .includes(role)
    ).length;
  }

  async createMember(data: {
    organizationId: string;
    userId: string;
    role: string;
  }): Promise<MemberRow> {
    const row = { id: uuid(), ...data, createdAt: new Date() };
    await this.fork().insert(Member, row);
    return row;
  }

  async updateMemberRole(id: string, role: string): Promise<MemberRow | null> {
    await this.fork().nativeUpdate(Member, { id }, { role });
    return this.findMemberById(id);
  }

  async deleteMember(id: string) {
    await this.fork().nativeDelete(Member, { id });
  }

  // ------------------------------------------------------------ invitations

  async createInvitation(
    data: Omit<InvitationRow, 'id' | 'createdAt'>
  ): Promise<InvitationRow> {
    const row = { id: uuid(), ...data, createdAt: new Date() };
    await this.fork().insert(Invitation, row);
    return row;
  }

  async findInvitation(id: string): Promise<InvitationRow | null> {
    const i = await this.fork().findOne(Invitation, { id });
    return i ? pick<InvitationRow>(i, INVITATION_KEYS) : null;
  }

  async listInvitations(where: {
    organizationId?: string;
    email?: string;
    status?: string;
  }): Promise<InvitationRow[]> {
    const rows = await this.fork().find(Invitation, where, {
      orderBy: { createdAt: 'asc' }
    });
    return rows.map((i: AnyRow) => pick<InvitationRow>(i, INVITATION_KEYS));
  }

  async updateInvitation(
    id: string,
    data: Partial<
      Pick<InvitationRow, 'status' | 'expiresAt' | 'role' | 'teamId'>
    >
  ): Promise<InvitationRow | null> {
    await this.fork().nativeUpdate(Invitation, { id }, data);
    return this.findInvitation(id);
  }

  // ------------------------------------------------------------ teams

  async createTeam(organizationId: string, name: string): Promise<TeamRow> {
    const now = new Date();
    const row = {
      id: uuid(),
      organizationId,
      name,
      createdAt: now,
      updatedAt: now
    };
    await this.fork().insert(Team, row);
    return row;
  }

  async findTeam(id: string): Promise<TeamRow | null> {
    const t = await this.fork().findOne(Team, { id });
    return t ? pick<TeamRow>(t, TEAM_KEYS) : null;
  }

  async listTeams(organizationId: string): Promise<TeamRow[]> {
    const rows = await this.fork().find(
      Team,
      { organizationId },
      { orderBy: { createdAt: 'asc' } }
    );
    return rows.map((t: AnyRow) => pick<TeamRow>(t, TEAM_KEYS));
  }

  async updateTeam(id: string, name: string): Promise<TeamRow | null> {
    await this.fork().nativeUpdate(
      Team,
      { id },
      { name, updatedAt: new Date() }
    );
    return this.findTeam(id);
  }

  async deleteTeam(id: string) {
    const em = this.fork();
    await em.nativeDelete(TeamMember, { teamId: id });
    await em.nativeDelete(Team, { id });
  }

  async findTeamMember(teamId: string, userId: string) {
    const t = await this.fork().findOne(TeamMember, { teamId, userId });
    return t ? pick<TeamMemberRow>(t, TEAM_MEMBER_KEYS) : null;
  }

  async addTeamMember(teamId: string, userId: string): Promise<TeamMemberRow> {
    const existing = await this.findTeamMember(teamId, userId);
    if (existing) return existing;
    const row = { id: uuid(), teamId, userId, createdAt: new Date() };
    await this.fork().insert(TeamMember, row);
    return row;
  }

  async removeTeamMember(teamId: string, userId: string) {
    await this.fork().nativeDelete(TeamMember, { teamId, userId });
  }

  async listTeamMembers(teamId: string): Promise<TeamMemberRow[]> {
    const rows = await this.fork().find(
      TeamMember,
      { teamId },
      { orderBy: { createdAt: 'asc' } }
    );
    return rows.map((t: AnyRow) => pick<TeamMemberRow>(t, TEAM_MEMBER_KEYS));
  }

  async listUserTeams(userId: string): Promise<TeamRow[]> {
    const em = this.fork();
    const memberships = await em.find(TeamMember, { userId });
    if (!memberships.length) return [];
    const rows = await em.find(
      Team,
      { id: { $in: memberships.map((m: AnyRow) => m.teamId) } },
      { orderBy: { createdAt: 'asc' } }
    );
    return rows.map((t: AnyRow) => pick<TeamRow>(t, TEAM_KEYS));
  }

  async removeUserFromOrganizationTeams(
    organizationId: string,
    userId: string
  ) {
    const teams = await this.listTeams(organizationId);
    if (teams.length)
      await this.fork().nativeDelete(TeamMember, {
        userId,
        teamId: { $in: teams.map((t) => t.id) }
      });
  }

  // ------------------------------------------------------------ dynamic roles

  async listRoles(organizationId: string): Promise<OrganizationRoleRow[]> {
    const rows = await this.fork().find(
      OrganizationRole,
      { organizationId },
      { orderBy: { createdAt: 'asc' } }
    );
    return rows.map((r: AnyRow) => pick<OrganizationRoleRow>(r, ROLE_KEYS));
  }

  async findRole(
    organizationId: string,
    by: { role?: string; id?: string }
  ): Promise<OrganizationRoleRow | null> {
    const r = await this.fork().findOne(OrganizationRole, {
      organizationId,
      ...(by.id ? { id: by.id } : { role: by.role })
    });
    return r ? pick<OrganizationRoleRow>(r, ROLE_KEYS) : null;
  }

  async createRole(
    organizationId: string,
    role: string,
    permission: Record<string, string[]>
  ): Promise<OrganizationRoleRow> {
    const now = new Date();
    const row = {
      id: uuid(),
      organizationId,
      role,
      permission,
      createdAt: now,
      updatedAt: now
    };
    await this.fork().insert(OrganizationRole, row);
    return row;
  }

  async updateRole(
    id: string,
    data: { role?: string; permission?: Record<string, string[]> }
  ): Promise<OrganizationRoleRow | null> {
    const em = this.fork();
    const r = await em.findOne(OrganizationRole, { id });
    if (!r) return null;
    em.assign(r, { ...data, updatedAt: new Date() });
    await em.flush();
    return pick<OrganizationRoleRow>(r, ROLE_KEYS);
  }

  async deleteRole(id: string) {
    await this.fork().nativeDelete(OrganizationRole, { id });
  }

  // ------------------------------------------------------------ signing keys

  async listSigningKeys(): Promise<SigningKeyRow[]> {
    const rows = await this.fork().find(
      SigningKey,
      {},
      { orderBy: { createdAt: 'desc' } }
    );
    return rows.map((r: AnyRow) => ({
      id: r.id,
      alg: r.alg,
      crv: r.crv ?? null,
      publicJwk: r.publicJwk,
      privateKey: plain<string | null>(r.privateKey) ?? null,
      createdAt: r.createdAt,
      retiredAt: r.retiredAt ?? null,
      expiresAt: r.expiresAt ?? null
    }));
  }

  async createSigningKey(row: SigningKeyRow) {
    const em = this.fork();
    em.create(SigningKey, row);
    await em.flush();
  }

  async retireSigningKeys(exceptId: string, retiredAt: Date, expiresAt: Date) {
    await this.fork().nativeUpdate(
      SigningKey,
      { id: { $ne: exceptId }, retiredAt: null },
      { retiredAt, expiresAt }
    );
  }

  // ------------------------------------------------------------ reset tokens

  async createResetToken(token: string, userId: string, expiresAt: Date) {
    const em = this.fork();
    await em.nativeDelete(ResetToken, {
      $or: [{ expiresAt: { $lt: new Date() } }, { consumedAt: { $ne: null } }]
    });
    await em.insert(ResetToken, {
      tokenHash: sha256Hex(token),
      userId,
      expiresAt,
      consumedAt: null
    });
  }

  async findLiveResetToken(token: string): Promise<{ userId: string } | null> {
    const r = await this.fork().findOne(ResetToken, {
      tokenHash: sha256Hex(token),
      consumedAt: null,
      expiresAt: { $gt: new Date() }
    });
    return r ? { userId: r.userId as string } : null;
  }

  /** Atomically consumes a live token; null when unknown, expired or used. */
  async consumeResetToken(token: string): Promise<{ userId: string } | null> {
    const live = await this.findLiveResetToken(token);
    if (!live) return null;
    const updated = await this.fork().nativeUpdate(
      ResetToken,
      {
        tokenHash: sha256Hex(token),
        consumedAt: null,
        expiresAt: { $gt: new Date() }
      },
      { consumedAt: new Date() }
    );
    return updated === 1 ? live : null;
  }

  // ------------------------------------------------------------ OAuth state

  async saveOAuthState(
    state: string,
    value: Record<string, unknown>,
    expiresAt: Date
  ) {
    const em = this.fork();
    await em.nativeDelete(OAuthState, { expiresAt: { $lt: new Date() } });
    await em.insert(OAuthState, { state, value, expiresAt });
  }

  /** Single use: deletes and returns the state record when it is live. */
  async takeOAuthState(state: string): Promise<Record<string, unknown> | null> {
    const em = this.fork();
    const row = await em.findOne(OAuthState, { state });
    if (!row) return null;
    const deleted = await em.nativeDelete(OAuthState, { state });
    if (deleted !== 1 || (row.expiresAt as Date).getTime() < Date.now())
      return null;
    return row.value as Record<string, unknown>;
  }
}
