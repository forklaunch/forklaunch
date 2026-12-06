import { describe, expect, it } from 'vitest';
import { sha256Hex } from '../domain/auth/crypto/random';
import {
  GOOGLE_ISSUER,
  ImportError,
  planImport,
  RETIRED_KEY_GRACE_MS,
  type SourceTables
} from '../domain/auth/importer';

// The end-to-end run (real iam-better-auth database -> iam-base, then sign-in,
// pre-cutover cookies and JWTs) is described in the PR; this covers the mapping.
const now = new Date('2026-12-04T12:00:00Z');
const t = new Date('2026-12-01T00:00:00Z');
const U1 = '11111111-1111-4111-8111-111111111111';
const O1 = '22222222-2222-4222-8222-222222222222';
const SCRYPT =
  '12ca7d64d594d1bc63012fbba9b6931b:46eca61bd666dee3d2a9b1b3c530f90a7db874f178a0717c48893feb1aeb383fc93772d432b9b1656f469e1b3387014531636e679d710250d02e21063106e4f7';

function source(overrides: Partial<SourceTables> = {}): SourceTables {
  return {
    user: [
      {
        id: U1,
        email: 'Ada@Example.com',
        name: 'Ada L',
        first_name: 'Ada',
        last_name: 'L',
        email_verified: true,
        phone_number: null,
        image: null,
        subscription: null,
        provider_fields: null,
        created_at: t,
        updated_at: t
      }
    ],
    account: [
      {
        id: 'a1',
        user_id: U1,
        provider_id: 'credential',
        account_id: U1,
        password: 'sealed-password',
        encryption_policy: 'iam-service-v1',
        created_at: t,
        updated_at: t
      },
      {
        id: 'a2',
        user_id: U1,
        provider_id: 'google',
        account_id: 'google-sub',
        scope: 'openid,email',
        access_token: 'sealed-token',
        encryption_policy: 'iam-service-v1',
        created_at: t,
        updated_at: t
      },
      {
        id: 'a3',
        user_id: U1,
        provider_id: 'github',
        account_id: 'gh',
        encryption_policy: 'iam-service-v1',
        created_at: t,
        updated_at: t
      }
    ],
    session: [
      {
        id: 's1',
        user_id: U1,
        token: 'live-token',
        expires_at: new Date(now.getTime() + 1000),
        active_organization_id: O1,
        active_team_id: 'not-a-uuid',
        created_at: t,
        updated_at: t
      },
      {
        id: 's2',
        user_id: U1,
        token: 'old-token',
        expires_at: new Date(now.getTime() - 1000),
        created_at: t,
        updated_at: t
      }
    ],
    organization: [
      {
        id: O1,
        name: 'Org',
        slug: 'org',
        logo: 'https://example.com/l.png',
        metadata: '{"a":1}',
        domain: null,
        subscription: null,
        status: null,
        created_at: t,
        updated_at: t
      }
    ],
    member: [],
    invitation: [
      {
        id: 'i1',
        organization_id: O1,
        email: 'Bob@Example.com',
        role: null,
        status: 'pending',
        inviter_id: U1,
        team_id: null,
        expires_at: t,
        created_at: t
      }
    ],
    team: [],
    team_member: [],
    organization_role: [
      {
        id: 'r1',
        organization_id: O1,
        role: 'auditor',
        permission: '{"platform":["platform:read"],"widgets":["x"]}',
        created_at: t,
        updated_at: t
      }
    ],
    jwks: [
      {
        id: 'k1',
        alg: 'EdDSA',
        crv: 'Ed25519',
        public_key: '{"kty":"OKP","crv":"Ed25519","x":"abc"}',
        private_key: 'sealed-private',
        encryption_policy: 'iam-service-v1',
        expires_at: null,
        created_at: t,
        updated_at: t
      }
    ],
    ...overrides
  };
}

const open = (c: string) => (c === 'sealed-password' ? SCRYPT : null);

describe('Better Auth import mapping', () => {
  const plan = planImport(source(), open, now);

  it('lowercases emails and keeps user fields', () => {
    expect(plan.rows.user[0]).toMatchObject({
      id: U1,
      email: 'ada@example.com',
      name: 'Ada L',
      emailVerified: true
    });
  });

  it('keeps the Better Auth scrypt hash as is (rehashed at next sign-in)', () => {
    expect(plan.rows.credential).toEqual([
      expect.objectContaining({ userId: U1, passwordHash: SCRYPT })
    ]);
  });

  it('maps Google to an external identity and drops its tokens', () => {
    expect(plan.rows.external_identity).toEqual([
      {
        issuer: GOOGLE_ISSUER,
        subject: 'google-sub',
        userId: U1,
        providerId: 'google',
        scope: 'openid,email',
        createdAt: t,
        updatedAt: t
      }
    ]);
    expect(plan.skipped['account: provider github']).toBe(1);
  });

  it('keeps live sessions by token hash and skips expired ones', () => {
    expect(plan.rows.session).toHaveLength(1);
    expect(plan.rows.session[0]).toMatchObject({
      id: 's1',
      token: 'live-token',
      tokenHash: sha256Hex('live-token'),
      activeOrganizationId: O1,
      activeTeamId: null
    });
    expect(plan.skipped['session: expired']).toBe(1);
  });

  it('maps organization logo, metadata and defaults', () => {
    expect(plan.rows.organization[0]).toMatchObject({
      logoUrl: 'https://example.com/l.png',
      metadata: { a: 1 },
      subscription: 'free',
      status: 'active'
    });
  });

  it('defaults an invitation role and parses role permissions', () => {
    expect(plan.rows.invitation[0]).toMatchObject({
      role: 'member',
      email: 'bob@example.com'
    });
    expect(plan.rows.organization_role[0].permission).toEqual({
      platform: ['platform:read'],
      widgets: ['x']
    });
    expect(plan.warnings.some((w) => w.includes('widgets'))).toBe(true);
  });

  it('imports signing keys public-only, retired, for 15 minutes', () => {
    expect(plan.rows.signing_key[0]).toEqual({
      id: 'k1',
      alg: 'EdDSA',
      crv: 'Ed25519',
      publicJwk: { kty: 'OKP', crv: 'Ed25519', x: 'abc' },
      privateKey: null,
      createdAt: t,
      retiredAt: now,
      expiresAt: new Date(now.getTime() + RETIRED_KEY_GRACE_MS)
    });
  });

  it('stops on a missing or unknown encryption policy marker', () => {
    const bad = source();
    bad.jwks[0].encryption_policy = null;
    expect(() => planImport(bad, open, now)).toThrow(ImportError);
    const legacy = source();
    legacy.account[0].encryption_policy = 'legacy';
    expect(() => planImport(legacy, open, now)).toThrow(/encryption_policy/);
  });

  it('stops when a password does not decrypt', () => {
    expect(() => planImport(source(), () => null, now)).toThrow(
      /does not decrypt/
    );
  });

  it('stops on emails that collide once lowercased', () => {
    const dup = source();
    dup.user.push({ ...dup.user[0], id: 'other', email: 'ada@example.com' });
    expect(() => planImport(dup, open, now)).toThrow(/case/);
  });
});
