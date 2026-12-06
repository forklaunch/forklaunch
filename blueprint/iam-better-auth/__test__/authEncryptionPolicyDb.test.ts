import {
  createTenantFilterDef,
  deanon,
  setupTenantFilter
} from '@forklaunch/core/persistence';
import {
  AUTH_ENCRYPTION_CONTEXT,
  AUTH_ENCRYPTION_POLICY,
  createAuthEncryptionOrm,
  withAuthEncryptionPolicy
} from '../domain/utils/authEncryptionPolicy.util';
import { Jwks, Member } from '../persistence/entities';
import {
  cleanupTestDatabase,
  clearDatabase,
  setupTestDatabase,
  TestSetupResult
} from './test-utils';

/**
 * Better Auth is handed `createAuthEncryptionOrm(Orm)` and reads through its
 * `em`. The policy check reads through a fork bound to the IAM service context with
 * `wrapEmWithTenantContext`, which sets the tenant filter's parameter. These
 * run it against Postgres with the tenant filter registered as `server.ts`
 * does, to show the binding neither partitions the signing-key history nor
 * steps outside the caller's transaction.
 */
describe('auth encryption policy check on Postgres', () => {
  let orm: NonNullable<TestSetupResult['orm']>;

  beforeAll(async () => {
    const setup = await setupTestDatabase();
    if (!setup.orm) throw new Error('ORM not initialized');
    orm = setup.orm;
    setupTenantFilter(orm, { logger: { info: () => undefined } });
  });

  beforeEach(async () => {
    await clearDatabase({ orm });
    orm.em.clear();
  });

  afterAll(async () => {
    await cleanupTestDatabase();
  });

  const rotateKeys = (count: number) =>
    withAuthEncryptionPolicy(async () => {
      const em = orm.em.fork();
      for (let i = 0; i < count; i++)
        em.create(Jwks, {
          encryptionPolicy: AUTH_ENCRYPTION_POLICY,
          publicKey: `public-${i}`,
          privateKey: `private-${i}`,
          alg: 'EdDSA',
          crv: 'Ed25519'
        });
      await em.flush();
    });

  // A key in the middle of the rotated history, written outside the policy wrapper.
  const markLegacy = (policy: string | null) =>
    orm.em
      .fork()
      .nativeUpdate(
        Jwks,
        { publicKey: 'public-1' },
        { encryptionPolicy: policy }
      );

  // MongoDB transactions need a replica set the test container does not start.
  const itTransactional =
    process.env.DATABASE_TYPE === 'mongodb' ? it.skip : it;

  it('leaves Better Auth models outside the tenant filter it binds', () => {
    const { cond } = createTenantFilterDef();
    if (typeof cond !== 'function')
      throw new Error('expected a filter callback');
    const where = (entity: string) =>
      cond(
        { tenantId: AUTH_ENCRYPTION_CONTEXT },
        'read',
        orm.em,
        undefined,
        entity
      );
    expect(where(Jwks.meta.className)).toEqual({});
    expect(where('Account')).toEqual({});
    // The filter is live: a model with the tenant column is fenced.
    expect(where(Member.meta.className)).toEqual({
      organizationId: AUTH_ENCRYPTION_CONTEXT
    });
  });

  it('reads the complete rotated key history', async () => {
    await rotateKeys(3);
    const keys = await withAuthEncryptionPolicy(() =>
      createAuthEncryptionOrm(orm).em.find(Jwks, {})
    );
    expect(keys).toHaveLength(3);
    expect(keys.map((key) => key.encryptionPolicy)).toEqual(
      Array(3).fill(AUTH_ENCRYPTION_POLICY)
    );
    expect(keys.map((key) => deanon(key).privateKey).toSorted()).toEqual([
      'private-0',
      'private-1',
      'private-2'
    ]);
  });

  it.each([
    ['plaintext', null],
    ['legacy', 'legacy-v0']
  ])(
    'rejects a %s policy marker anywhere in the key history',
    async (_label, policy) => {
      await rotateKeys(3);
      await markLegacy(policy);
      await expect(
        withAuthEncryptionPolicy(() =>
          createAuthEncryptionOrm(orm).em.find(Jwks, {})
        )
      ).rejects.toThrow('migration');
    }
  );

  itTransactional(
    'sees a legacy key written earlier in the same transaction',
    async () => {
      await rotateKeys(3);
      const auth = createAuthEncryptionOrm(orm);
      await expect(
        withAuthEncryptionPolicy(() =>
          orm.em.transactional(async (tx) => {
            await tx.nativeUpdate(
              Jwks,
              { publicKey: 'public-1' },
              { encryptionPolicy: 'legacy-v0' }
            );
            await auth.em.find(Jwks, {});
          })
        )
      ).rejects.toThrow('migration');
      // The transaction rolled back, so the committed history is still valid.
      orm.em.clear();
      await expect(
        withAuthEncryptionPolicy(() => auth.em.find(Jwks, {}))
      ).resolves.toHaveLength(3);
    }
  );
});
