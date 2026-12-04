// Better Auth wire-compatible auth storage (plan/IAM-BASE-FIPS-AUTH.md section 10).
// Foreign keys map to their primary key (mapToPk), so rows carry plain ids.
import { defineComplianceEntity, fp } from '@forklaunch/core/persistence';
import { Organization } from '../organization.entity';
import { User } from '../user.entity';

const timestamps = {
  createdAt: fp
    .datetime()
    .onCreate(() => new Date())
    .compliance('none'),
  updatedAt: fp
    .datetime()
    .onCreate(() => new Date())
    .onUpdate(() => new Date())
    .compliance('none')
};

export const Credential = defineComplianceEntity({
  name: 'Credential',
  tableName: 'credential',
  properties: {
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .primary()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    passwordHash: fp.string().compliance('pci'),
    ...timestamps
  }
});

export const ExternalIdentity = defineComplianceEntity({
  name: 'ExternalIdentity',
  indexes: [
    { name: 'external_identity_user_id_index', properties: ['userId'] }
  ],
  tableName: 'external_identity',
  properties: {
    issuer: fp.string().primary().compliance('none'),
    subject: fp.string().primary().compliance('none'),
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    providerId: fp.string().compliance('none'),
    scope: fp.string().nullable().compliance('none'),
    ...timestamps
  }
});

export const AuthSession = defineComplianceEntity({
  name: 'AuthSession',
  indexes: [{ name: 'auth_session_user_id_index', properties: ['userId'] }],
  tableName: 'auth_session',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    tokenHash: fp.string().unique().compliance('none'),
    token: fp.string().compliance('pci'),
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    expiresAt: fp.datetime().compliance('none'),
    ipAddress: fp.string().nullable().compliance('none'),
    userAgent: fp.string().nullable().compliance('none'),
    activeOrganizationId: fp.uuid().nullable().compliance('none'),
    activeTeamId: fp.uuid().nullable().compliance('none'),
    dontRemember: fp.boolean().default(false).compliance('none'),
    ...timestamps
  }
});

export const Member = defineComplianceEntity({
  name: 'Member',
  indexes: [{ name: 'auth_member_user_id_index', properties: ['userId'] }],
  tableName: 'auth_member',
  uniques: [{ properties: ['organizationId', 'userId'] }],
  properties: {
    id: fp.uuid().primary().compliance('none'),
    organizationId: () =>
      fp
        .manyToOne(Organization)
        .mapToPk()
        .joinColumn('organization_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    role: fp.string().compliance('none'),
    createdAt: timestamps.createdAt
  }
});

export const Invitation = defineComplianceEntity({
  name: 'Invitation',
  indexes: [
    {
      name: 'auth_invitation_organization_id_index',
      properties: ['organizationId']
    }
  ],
  tableName: 'auth_invitation',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    organizationId: () =>
      fp
        .manyToOne(Organization)
        .mapToPk()
        .joinColumn('organization_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    email: fp.string().index().compliance('none'),
    role: fp.string().compliance('none'),
    status: fp.string().compliance('none'),
    inviterId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('inviter_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    teamId: fp.uuid().nullable().compliance('none'),
    expiresAt: fp.datetime().compliance('none'),
    createdAt: timestamps.createdAt
  }
});

export const Team = defineComplianceEntity({
  name: 'Team',
  indexes: [
    { name: 'auth_team_organization_id_index', properties: ['organizationId'] }
  ],
  tableName: 'auth_team',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    organizationId: () =>
      fp
        .manyToOne(Organization)
        .mapToPk()
        .joinColumn('organization_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    name: fp.string().compliance('none'),
    ...timestamps
  }
});

export const TeamMember = defineComplianceEntity({
  name: 'TeamMember',
  indexes: [{ name: 'auth_team_member_user_id_index', properties: ['userId'] }],
  tableName: 'auth_team_member',
  uniques: [{ properties: ['teamId', 'userId'] }],
  properties: {
    id: fp.uuid().primary().compliance('none'),
    teamId: () =>
      fp
        .manyToOne(Team)
        .mapToPk()
        .joinColumn('team_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    createdAt: timestamps.createdAt
  }
});

export const OrganizationRole = defineComplianceEntity({
  name: 'OrganizationRole',
  tableName: 'auth_organization_role',
  uniques: [{ properties: ['organizationId', 'role'] }],
  properties: {
    id: fp.uuid().primary().compliance('none'),
    organizationId: () =>
      fp
        .manyToOne(Organization)
        .mapToPk()
        .joinColumn('organization_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    role: fp.string().compliance('none'),
    permission: fp.json<Record<string, string[]>>().compliance('none'),
    ...timestamps
  }
});

export const SigningKey = defineComplianceEntity({
  name: 'SigningKey',
  tableName: 'signing_key',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    alg: fp.string().compliance('none'),
    crv: fp.string().nullable().compliance('none'),
    publicJwk: fp.json<Record<string, unknown>>().compliance('none'),
    // PKCS#8 PEM; null for imported public-only (retired) keys.
    privateKey: fp.string().nullable().compliance('pci'),
    createdAt: timestamps.createdAt,
    retiredAt: fp.datetime().nullable().compliance('none'),
    expiresAt: fp.datetime().nullable().compliance('none')
  }
});

export const ResetToken = defineComplianceEntity({
  name: 'ResetToken',
  indexes: [{ name: 'reset_token_user_id_index', properties: ['userId'] }],
  tableName: 'reset_token',
  properties: {
    tokenHash: fp.string().primary().compliance('none'),
    userId: () =>
      fp
        .manyToOne(User)
        .mapToPk()
        .joinColumn('user_id')
        .updateRule('cascade')
        .deleteRule('cascade'),
    expiresAt: fp.datetime().compliance('none'),
    consumedAt: fp.datetime().nullable().compliance('none')
  }
});

export const OAuthState = defineComplianceEntity({
  name: 'OAuthState',
  tableName: 'oauth_state',
  properties: {
    state: fp.string().primary().compliance('none'),
    value: fp.json<Record<string, unknown>>().compliance('none'),
    expiresAt: fp.datetime().compliance('none')
  }
});
