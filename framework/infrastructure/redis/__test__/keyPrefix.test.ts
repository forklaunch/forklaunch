import { OpenTelemetryCollector } from '@forklaunch/core/http';
import { FieldEncryptor } from '@forklaunch/core/persistence';
import { createClient } from 'redis';
import { GenericContainer, StartedTestContainer } from 'testcontainers';
import { RedisTtlCache, redisKeyPrefix } from '../index';

/**
 * A shared-pool tenant: an ACL user that may only touch `fl_app:*`, the way
 * the platform partitions one Redis between apps. A key outside that pattern
 * is answered NOPERM.
 */
describe('redisTtlCache key prefix', () => {
  let container: StartedTestContainer;
  let url: string;
  const caches: RedisTtlCache[] = [];

  const cache = (keyPrefix?: string) => {
    const c = new RedisTtlCache(
      5000,
      new OpenTelemetryCollector('test'),
      { url },
      { enabled: true, level: 'info' },
      { encryptor: new FieldEncryptor('test-encryption-key-for-redis-tests') },
      keyPrefix === undefined ? {} : { keyPrefix }
    );
    caches.push(c);
    return c;
  };

  beforeAll(async () => {
    container = await new GenericContainer('redis')
      .withExposedPorts(6379)
      .start();
    const host = container.getHost();
    const port = container.getMappedPort(6379);
    const admin = createClient({ url: `redis://${host}:${port}` });
    await admin.connect();
    await admin.sendCommand([
      'ACL',
      'SETUSER',
      'tenant',
      'on',
      '>tenant-pw',
      '~fl_app:*',
      '+@all',
      '-@dangerous'
    ]);
    await admin.quit();
    url = `redis://tenant:tenant-pw@${host}:${port}`;
  }, 30000);

  afterEach(() => vi.unstubAllEnvs());

  afterAll(async () => {
    for (const c of caches) await c.disconnect().catch(() => undefined);
    if (container) await container.stop({ remove: true, removeVolumes: true });
  }, 30000);

  it('reads the platform prefix from the environment', () => {
    expect(redisKeyPrefix({ REDIS_KEY_PREFIX: 'fl_app:' })).toBe('fl_app');
    expect(redisKeyPrefix({ FORKLAUNCH_REDIS_KEY_PREFIX: ' fl_app ' })).toBe(
      'fl_app'
    );
    expect(redisKeyPrefix({})).toBeUndefined();
  });

  it('without a prefix, a shared-pool tenant is refused (NOPERM)', async () => {
    await expect(
      cache('').putRecord({ key: 'k', value: 1, ttlMilliseconds: 5000 })
    ).rejects.toThrow(/NOPERM/);
  });

  it('with the platform prefix, every operation stays inside the tenant namespace', async () => {
    vi.stubEnv('REDIS_KEY_PREFIX', 'fl_app');
    const c = cache();
    expect(c.getKeyPrefix()).toBe('fl_app:');

    await c.putRecord({
      key: 'payment_link:1',
      value: { a: 1 },
      ttlMilliseconds: 5000
    });
    expect(
      await c.putRecordIfAbsent({
        key: 'claim',
        value: 1,
        ttlMilliseconds: 5000
      })
    ).toBe(true);
    await c.putBatchRecords([
      { key: 'batch:a', value: 'a', ttlMilliseconds: 5000 },
      { key: 'batch:b', value: 'b', ttlMilliseconds: 5000 }
    ]);
    expect((await c.readRecord('payment_link:1')).key).toBe('payment_link:1');
    expect((await c.readRecord<{ a: number }>('payment_link:1')).value).toEqual(
      { a: 1 }
    );
    expect((await c.listKeys('batch:')).sort()).toEqual(['batch:a', 'batch:b']);
    expect(
      (await c.readBatchRecords<string>('batch:')).map((r) => r.key).sort()
    ).toEqual(['batch:a', 'batch:b']);
    expect(await c.readBatchRecords<string>(['batch:a'])).toMatchObject([
      { key: 'batch:a', value: 'a' }
    ]);
    expect(await c.peekRecord('payment_link:1')).toBe(true);
    expect(await c.peekBatchRecords('batch:')).toEqual([true, true]);

    await c.enqueueRecord('jobs', 1);
    await c.enqueueBatchRecords('jobs', [2, 3]);
    expect(await c.peekQueueRecord<number>('jobs')).toBe(1);
    expect(await c.dequeueRecord<number>('jobs')).toBe(1);
    expect(await c.dequeueBatchRecords<number>('jobs', 2)).toEqual([2, 3]);

    await c.deleteRecord('payment_link:1');
    await c.deleteBatchRecords(['batch:a', 'batch:b']);
    expect(await c.peekRecord('payment_link:1')).toBe(false);

    // what Redis actually holds is prefixed
    expect(await c.getClient().exists('fl_app:claim')).toBe(1);
  });

  it('an explicit keyPrefix wins over the environment', async () => {
    vi.stubEnv('REDIS_KEY_PREFIX', 'other');
    const c = cache('fl_app');
    await c.putRecord({ key: 'explicit', value: 1, ttlMilliseconds: 5000 });
    expect(await c.getClient().exists('fl_app:explicit')).toBe(1);
  });
});
