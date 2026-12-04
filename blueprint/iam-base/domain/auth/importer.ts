/**
 * Better Auth -> iam-base import (plan/IAM-BASE-FIPS-AUTH.md section 11):
 * the row mapping and the writer. scripts/import-better-auth.ts is the
 * command that reads the Better Auth database and calls these.
 */
import { withEncryptionContext } from '@forklaunch/core/persistence';
import type { EntityManager } from '@mikro-orm/core';
import { invalidResources } from './accessControl';
import { sha256Hex } from './crypto/random';
import { AUTH_ENCRYPTION_CONTEXT } from './router';
import {
  AuthSession,
  Credential,
  ExternalIdentity,
  Invitation,
  Member,
  Organization,
  OrganizationRole,
  SigningKey,
  Team,
  TeamMember,
  User
} from '../../persistence/entities';

export const AUTH_ENCRYPTION_POLICY = 'iam-service-v1';
export const GOOGLE_ISSUER = 'https://accounts.google.com';
/** Imported Better Auth public keys keep verifying old tokens this long. */
export const RETIRED_KEY_GRACE_MS = 15 * 60 * 1000;
const ORG_STATUSES = new Set(['active', 'inactive']);
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

type Row = Record<string, unknown>;

/** Better Auth's tables, as read from its database. */
export interface SourceTables {
  user: Row[];
  account: Row[];
  session: Row[];
  organization: Row[];
  member: Row[];
  invitation: Row[];
  team: Row[];
  team_member: Row[];
  organization_role: Row[];
  jwks: Row[];
}

export const SOURCE_TABLES: (keyof SourceTables)[] = [
  'user',
  'account',
  'session',
  'organization',
  'member',
  'invitation',
  'team',
  'team_member',
  'organization_role',
  'jwks'
];

/** iam-base rows, in insert order (parents first). */
export interface TargetRows {
  user: Row[];
  organization: Row[];
  credential: Row[];
  external_identity: Row[];
  session: Row[];
  member: Row[];
  invitation: Row[];
  team: Row[];
  team_member: Row[];
  organization_role: Row[];
  signing_key: Row[];
}

export interface ImportPlan {
  rows: TargetRows;
  /** Source rows that are intentionally not imported, by reason. */
  skipped: Record<string, number>;
  /** Imported, but worth a look. */
  warnings: string[];
}

export class ImportError extends Error {}

const date = (value: unknown): Date =>
  value instanceof Date ? value : new Date(String(value));
const optDate = (value: unknown): Date | null =>
  value === null || value === undefined ? null : date(value);
const str = (value: unknown): string =>
  typeof value === 'string' ? value : JSON.stringify(value);
const optStr = (value: unknown): string | null =>
  value === null || value === undefined ? null : str(value);
const optUuid = (value: unknown): string | null => {
  const s = optStr(value);
  return s && UUID.test(s) ? s : null;
};
const json = (value: unknown): unknown =>
  typeof value === 'string' ? JSON.parse(value) : (value ?? null);

function count(skipped: Record<string, number>, reason: string) {
  skipped[reason] = (skipped[reason] ?? 0) + 1;
}

/**
 * Maps Better Auth rows onto iam-base rows (section 11's table). Pure: `open`
 * decrypts a field-encrypted Better Auth value, `now` is the cutover time.
 */
export function planImport(
  source: SourceTables,
  open: (ciphertext: string) => string | null,
  now: Date
): ImportPlan {
  const skipped: Record<string, number> = {};
  const warnings: string[] = [];

  // The policy marker guards every encrypted table, whether or not its
  // encrypted columns are imported.
  for (const table of ['account', 'jwks'] as const) {
    const bad = source[table].filter(
      (r) => r.encryption_policy !== AUTH_ENCRYPTION_POLICY
    );
    if (bad.length)
      throw new ImportError(
        `${bad.length} ${table} row(s) have encryption_policy ` +
          `${JSON.stringify([...new Set(bad.map((r) => r.encryption_policy ?? null))])}, ` +
          `not "${AUTH_ENCRYPTION_POLICY}". They need the explicit ciphertext ` +
          'migration in iam-better-auth/AUTH_ENCRYPTION_POLICY.md first.'
      );
  }

  const user = source.user.map((u) => ({
    id: str(u.id),
    email: str(u.email).toLowerCase(),
    name: str(u.name ?? ''),
    firstName: str(u.first_name ?? ''),
    lastName: str(u.last_name ?? ''),
    phoneNumber: optStr(u.phone_number),
    image: optStr(u.image),
    emailVerified: Boolean(u.email_verified),
    subscription: optStr(u.subscription),
    providerFields: u.provider_fields ?? null,
    createdAt: date(u.created_at),
    updatedAt: date(u.updated_at)
  }));
  const emails = new Map<string, number>();
  for (const u of user) emails.set(u.email, (emails.get(u.email) ?? 0) + 1);
  const duplicates = [...emails].filter(([, n]) => n > 1).map(([e]) => e);
  if (duplicates.length)
    throw new ImportError(
      `Emails differ only by case for ${duplicates.length} user(s): ${duplicates.join(', ')}. Merge them first.`
    );

  const credential: Row[] = [];
  const externalIdentity: Row[] = [];
  for (const a of source.account) {
    const provider = str(a.provider_id);
    if (provider === 'credential') {
      if (a.password === null || a.password === undefined) {
        count(skipped, 'account: credential without a password');
        continue;
      }
      const passwordHash = open(str(a.password));
      if (!passwordHash)
        throw new ImportError(
          `account ${str(a.id)}: the password does not decrypt with this ENCRYPTION_KEY.`
        );
      credential.push({
        userId: str(a.user_id),
        passwordHash,
        createdAt: date(a.created_at),
        updatedAt: date(a.updated_at)
      });
    } else if (provider === 'google') {
      externalIdentity.push({
        issuer: GOOGLE_ISSUER,
        subject: str(a.account_id),
        userId: str(a.user_id),
        providerId: 'google',
        scope: optStr(a.scope),
        createdAt: date(a.created_at),
        updatedAt: date(a.updated_at)
      });
    } else count(skipped, `account: provider ${provider}`);
  }

  const session: Row[] = [];
  for (const s of source.session) {
    if (date(s.expires_at) <= now) {
      count(skipped, 'session: expired');
      continue;
    }
    const token = str(s.token);
    session.push({
      id: str(s.id),
      tokenHash: sha256Hex(token),
      token,
      userId: str(s.user_id),
      expiresAt: date(s.expires_at),
      ipAddress: optStr(s.ip_address),
      userAgent: optStr(s.user_agent),
      activeOrganizationId: optUuid(s.active_organization_id),
      activeTeamId: optUuid(s.active_team_id),
      dontRemember: false,
      createdAt: date(s.created_at),
      updatedAt: date(s.updated_at)
    });
  }

  const organization = source.organization.map((o) => {
    const status = optStr(o.status) ?? 'active';
    if (!ORG_STATUSES.has(status))
      throw new ImportError(
        `organization ${str(o.id)}: status "${status}" is not active or inactive.`
      );
    return {
      id: str(o.id),
      name: str(o.name),
      slug: optStr(o.slug),
      logoUrl: optStr(o.logo),
      metadata: json(o.metadata),
      domain: optStr(o.domain),
      subscription: optStr(o.subscription) ?? 'free',
      status,
      providerFields: null,
      createdAt: date(o.created_at),
      updatedAt: date(o.updated_at)
    };
  });

  const member = source.member.map((m) => ({
    id: str(m.id),
    organizationId: str(m.organization_id),
    userId: str(m.user_id),
    role: str(m.role),
    createdAt: date(m.created_at)
  }));

  const invitation = source.invitation.map((i) => ({
    id: str(i.id),
    organizationId: str(i.organization_id),
    email: str(i.email).toLowerCase(),
    role: optStr(i.role) ?? 'member',
    status: str(i.status),
    inviterId: str(i.inviter_id),
    teamId: optUuid(i.team_id),
    expiresAt: date(i.expires_at),
    createdAt: date(i.created_at)
  }));

  const team = source.team.map((t) => ({
    id: str(t.id),
    organizationId: str(t.organization_id),
    name: str(t.name),
    createdAt: date(t.created_at),
    updatedAt: date(t.updated_at)
  }));

  const teamMember = source.team_member.map((t) => ({
    id: str(t.id),
    teamId: str(t.team_id),
    userId: str(t.user_id),
    createdAt: date(t.created_at)
  }));

  const organizationRole = source.organization_role.map((r) => {
    const permission = json(r.permission) as Record<string, string[]>;
    const unknown = invalidResources(permission ?? {});
    if (unknown.length)
      warnings.push(
        `organization_role ${str(r.id)} (${str(r.role)}) names resources outside the access-control statement: ${unknown.join(', ')}`
      );
    return {
      id: str(r.id),
      organizationId: str(r.organization_id),
      role: str(r.role),
      permission,
      createdAt: date(r.created_at),
      updatedAt: date(r.updated_at)
    };
  });

  const signingKey: Row[] = [];
  for (const k of source.jwks) {
    const publicJwk = json(k.public_key) as Record<string, unknown>;
    const alg =
      optStr(k.alg) ??
      (publicJwk.kty === 'OKP'
        ? 'EdDSA'
        : publicJwk.crv === 'P-384'
          ? 'ES384'
          : 'ES256');
    // Better Auth's jwks.expires_at, when set, still bounds the key.
    const own = optDate(k.expires_at);
    const grace = new Date(now.getTime() + RETIRED_KEY_GRACE_MS);
    if (own && own <= now) {
      count(skipped, 'jwks: expired');
      continue;
    }
    signingKey.push({
      id: str(k.id),
      alg,
      crv: optStr(k.crv) ?? optStr(publicJwk.crv),
      publicJwk,
      privateKey: null,
      createdAt: date(k.created_at),
      retiredAt: now,
      expiresAt: own && own < grace ? own : grace
    });
  }
  if (signingKey.length)
    warnings.push(
      `${signingKey.length} Better Auth signing key(s) imported public-only and retired; ` +
        'iam-base mints a fresh ES384 key on first start.'
    );

  return {
    rows: {
      user,
      organization,
      credential,
      external_identity: externalIdentity,
      session,
      member,
      invitation,
      team,
      team_member: teamMember,
      organization_role: organizationRole,
      signing_key: signingKey
    },
    skipped,
    warnings
  };
}

export const ENTITIES = {
  user: { entity: User, key: ['id'] },
  organization: { entity: Organization, key: ['id'] },
  credential: { entity: Credential, key: ['userId'] },
  external_identity: { entity: ExternalIdentity, key: ['issuer', 'subject'] },
  session: { entity: AuthSession, key: ['id'] },
  member: { entity: Member, key: ['id'] },
  invitation: { entity: Invitation, key: ['id'] },
  team: { entity: Team, key: ['id'] },
  team_member: { entity: TeamMember, key: ['id'] },
  organization_role: { entity: OrganizationRole, key: ['id'] },
  signing_key: { entity: SigningKey, key: ['id'] }
} as const;

const BATCH = 500;

export interface ImportResult {
  table: string;
  expected: number;
  imported: number;
}

/**
 * Writes the plan: one transaction per table batch, upsert by primary key.
 * Signing keys that already exist are left alone so a re-run does not extend
 * their grace period. Returns the expected and found counts per table.
 */
export async function applyImport(
  em: EntityManager,
  plan: ImportPlan
): Promise<ImportResult[]> {
  return withEncryptionContext(AUTH_ENCRYPTION_CONTEXT, async () => {
    const results: ImportResult[] = [];
    for (const [table, { entity, key }] of Object.entries(ENTITIES)) {
      const rows = plan.rows[table as keyof TargetRows];
      const where = (row: Row) =>
        Object.fromEntries(key.map((k) => [k, row[k]]));
      for (let i = 0; i < rows.length; i += BATCH) {
        const batch = rows.slice(i, i + BATCH);
        await em.fork({ clear: true }).transactional(async (tx) => {
          for (const row of batch) {
            const existing = await tx.findOne(
              entity as never,
              where(row) as never
            );
            if (existing) {
              if (table !== 'signing_key') tx.assign(existing, row as never);
            } else tx.create(entity as never, row as never);
          }
          await tx.flush();
        });
      }
      // Count what is there now, by the keys this run imported.
      let imported = 0;
      for (let i = 0; i < rows.length; i += BATCH) {
        const batch = rows.slice(i, i + BATCH);
        imported += await em
          .fork()
          .count(
            entity as never,
            (key.length === 1
              ? { [key[0]]: { $in: batch.map((r) => r[key[0]]) } }
              : { $or: batch.map(where) }) as never
          );
      }
      results.push({ table, expected: rows.length, imported });
    }
    return results;
  });
}

/** Reads every Better Auth table this import uses. */
export async function readSource(
  execute: (sql: string) => Promise<Row[]>,
  schema?: string
): Promise<SourceTables> {
  const prefix = schema ? `"${schema.replace(/"/g, '""')}".` : '';
  const tables = {} as SourceTables;
  for (const table of SOURCE_TABLES)
    tables[table] = await execute(`select * from ${prefix}"${table}"`);
  return tables;
}
