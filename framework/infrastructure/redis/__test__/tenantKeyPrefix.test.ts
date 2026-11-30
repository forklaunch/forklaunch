import { OpenTelemetryCollector } from '@forklaunch/core/http';
import { FieldEncryptor } from '@forklaunch/core/persistence';
import { createClient } from 'redis';
import { GenericContainer, StartedTestContainer } from 'testcontainers';
import { RedisTtlCache, tenantKeyPrefix } from '../index';

/**
 * A shared Redis pool gives each app a Redis user that may only touch keys
 * under its own prefix, with dangerous commands (KEYS among them) removed.
 * These tests set up the same user on a local Redis.
 */
const APP_PREFIX = 'fl_test_app_ab12:';
const TTL = 5000;
const POOL_ACL = `on >pool-pass ~${APP_PREFIX}* +@all -@dangerous +info`;

describe('tenantKeyPrefix', () => {
  it('is undefined on a dedicated Redis', () => {
    expect(tenantKeyPrefix({})).toBeUndefined();
    expect(tenantKeyPrefix({ REDIS_KEY_PREFIX: '   ' })).toBeUndefined();
  });

  it('reads REDIS_KEY_PREFIX first, then FORKLAUNCH_REDIS_KEY_PREFIX', () => {
    expect(
      tenantKeyPrefix({
        REDIS_KEY_PREFIX: 'fl_a:svc:',
        FORKLAUNCH_REDIS_KEY_PREFIX: 'fl_a:'
      })
    ).toBe('fl_a:svc:');
    expect(tenantKeyPrefix({ FORKLAUNCH_REDIS_KEY_PREFIX: 'fl_a:' })).toBe(
      'fl_a:'
    );
  });

  it('always ends in exactly one colon', () => {
    expect(tenantKeyPrefix({ REDIS_KEY_PREFIX: ' fl_a ' })).toBe('fl_a:');
    expect(tenantKeyPrefix({ REDIS_KEY_PREFIX: 'fl_a::' })).toBe('fl_a:');
  });

  it('ignores a value that is only colons', () => {
    expect(tenantKeyPrefix({ REDIS_KEY_PREFIX: ':::' })).toBeUndefined();
    expect(
      tenantKeyPrefix({
        REDIS_KEY_PREFIX: ':',
        FORKLAUNCH_REDIS_KEY_PREFIX: 'fl_a:'
      })
    ).toBe('fl_a:');
  });

  it('stays fast on a long run of colons', () => {
    const start = Date.now();
    expect(
      tenantKeyPrefix({ REDIS_KEY_PREFIX: `fl_a${':'.repeat(100_000)}x` })
    ).toBe(`fl_a${':'.repeat(100_000)}x:`);
    expect(Date.now() - start).toBeLessThan(100);
  });
});

describe('RedisTtlCache in a shared pool', () => {
  let container: StartedTestContainer;
  let url: string;
  let admin: ReturnType<typeof createClient>;
  const caches: RedisTtlCache[] = [];

  const makeCache = (
    options: { username?: string; password?: string; keyPrefix?: string },
    env: Record<string, string | undefined>
  ) => {
    const cache = new RedisTtlCache(
      5000,
      new OpenTelemetryCollector('test'),
      { url, ...options },
      { enabled: true, level: 'error' },
      { encryptor: new FieldEncryptor('test-encryption-key-for-redis-tests') },
      env
    );
    caches.push(cache);
    return cache;
  };

  /** Every key on the server, as stored. */
  const storedKeys = async () => (await admin.keys('*')).sort();

  beforeAll(async () => {
    container = await new GenericContainer('redis')
      .withExposedPorts(6379)
      .start();
    url = `redis://${container.getHost()}:${container.getMappedPort(6379)}`;
    admin = createClient({ url });
    await admin.connect();
    await admin.sendCommand([
      'ACL',
      'SETUSER',
      'pool-app',
      ...POOL_ACL.split(' ')
    ]);
  }, 60000);

  beforeEach(async () => {
    await admin.flushAll();
  });

  afterAll(async () => {
    for (const cache of caches) await cache.disconnect().catch(() => {});
    await admin?.quit();
    await container?.stop({ remove: true, removeVolumes: true });
  }, 30000);

  describe('as the pool user', () => {
    const asPoolUser = { username: 'pool-app', password: 'pool-pass' };

    it('is refused without the prefix (the bug)', async () => {
      const cache = makeCache(asPoolUser, {});
      await expect(
        cache.putRecord({ key: 'greeting', value: 'hi', ttlMilliseconds: TTL })
      ).rejects.toThrow(/NOPERM/);
    });

    it('works with the prefix the platform sets', async () => {
      const cache = makeCache(asPoolUser, {
        FORKLAUNCH_REDIS_KEY_PREFIX: APP_PREFIX
      });

      await cache.putRecord({
        key: 'greeting',
        value: 'hi',
        ttlMilliseconds: TTL
      });
      expect((await cache.readRecord('greeting')).value).toBe('hi');
      expect(await cache.peekRecord('greeting')).toBe(true);
      expect(
        await cache.putRecordIfAbsent({
          key: 'once',
          value: 1,
          ttlMilliseconds: TTL
        })
      ).toBe(true);
      expect(
        await cache.putRecordIfAbsent({
          key: 'once',
          value: 2,
          ttlMilliseconds: TTL
        })
      ).toBe(false);

      // Listing uses SCAN; KEYS is not allowed for a pool user.
      expect((await cache.listKeys('')).sort()).toEqual(['greeting', 'once']);

      await cache.enqueueRecord('jobs', { id: 1 });
      expect(await cache.dequeueRecord('jobs')).toEqual({ id: 1 });

      await cache.deleteRecord('greeting');
      expect(await cache.peekRecord('greeting')).toBe(false);

      expect(await storedKeys()).toEqual([`${APP_PREFIX}once`]);
    });
  });

  describe('every operation stays under the prefix', () => {
    const env = { REDIS_KEY_PREFIX: APP_PREFIX };

    it('single records', async () => {
      const cache = makeCache({}, env);
      await cache.putRecord({
        key: 'k1',
        value: { a: 1 },
        ttlMilliseconds: 2000
      });
      const record = await cache.readRecord<{ a: number }>('k1');
      expect(record.key).toBe('k1');
      expect(record.value).toEqual({ a: 1 });
      expect(record.ttlMilliseconds).toBeGreaterThan(0);
      expect(await storedKeys()).toEqual([`${APP_PREFIX}k1`]);
    });

    it('batches by key list and by prefix, returning bare keys', async () => {
      const cache = makeCache({}, env);
      await cache.putBatchRecords([
        { key: 'user:1', value: 'one', ttlMilliseconds: 2000 },
        { key: 'user:2', value: 'two', ttlMilliseconds: 2000 },
        { key: 'other', value: 'x', ttlMilliseconds: 2000 }
      ]);
      expect(await storedKeys()).toEqual([
        `${APP_PREFIX}other`,
        `${APP_PREFIX}user:1`,
        `${APP_PREFIX}user:2`
      ]);

      expect((await cache.listKeys('user:')).sort()).toEqual([
        'user:1',
        'user:2'
      ]);
      const byPrefix = await cache.readBatchRecords<string>('user:');
      expect(byPrefix.map((r) => [r.key, r.value]).sort()).toEqual([
        ['user:1', 'one'],
        ['user:2', 'two']
      ]);
      expect(await cache.peekBatchRecords('user:')).toEqual([true, true]);
      expect(
        (await cache.readBatchRecords<string>(['user:1', 'other'])).map(
          (r) => r.value
        )
      ).toEqual(['one', 'x']);

      await cache.deleteBatchRecords(['user:1', 'user:2']);
      expect(
        await cache.peekBatchRecords(['user:1', 'user:2', 'other'])
      ).toEqual([false, false, true]);
    });

    it('queues', async () => {
      const cache = makeCache({}, env);
      await cache.enqueueBatchRecords('q', ['a', 'b', 'c']);
      expect(await storedKeys()).toEqual([`${APP_PREFIX}q`]);
      expect(await cache.peekQueueRecord('q')).toBe('a');
      expect(await cache.peekQueueRecords('q', 2)).toEqual(['a', 'b']);
      expect(await cache.dequeueBatchRecords('q', 2)).toEqual(['a', 'b']);
      expect(await cache.dequeueRecord('q')).toBe('c');
    });

    it('encrypted values', async () => {
      const cache = makeCache({}, env);
      const compliance = { tenantId: 'tenant-1' } as never;
      await cache.putRecord(
        { key: 'secret', value: { pin: 1234 }, ttlMilliseconds: TTL },
        compliance
      );
      const raw = await admin.get(`${APP_PREFIX}secret`);
      expect(raw).toMatch(/^v\d:/);
      expect((await cache.readRecord('secret', compliance)).value).toEqual({
        pin: 1234
      });
    });

    it('a listing pattern only sees this app', async () => {
      await admin.set('fl_other_app_cd34:user:9', '"theirs"');
      const cache = makeCache({}, env);
      await cache.putRecord({
        key: 'user:1',
        value: 'mine',
        ttlMilliseconds: TTL
      });
      expect(await cache.listKeys('')).toEqual(['user:1']);
    });

    it('glob characters in the prefix are matched literally', async () => {
      await admin.set('fl_aXb:k', '"lookalike"');
      const cache = makeCache({}, { REDIS_KEY_PREFIX: 'fl_a?b:' });
      await cache.putRecord({ key: 'k', value: 'real', ttlMilliseconds: TTL });
      expect(await cache.listKeys('')).toEqual(['k']);
    });
  });

  describe('without a pool', () => {
    it('stores bare keys, as before', async () => {
      const cache = makeCache({}, {});
      await cache.putRecord({ key: 'plain', value: 1, ttlMilliseconds: TTL });
      expect(await storedKeys()).toEqual(['plain']);
      expect(await cache.listKeys('pl')).toEqual(['plain']);
    });

    it('honours a keyPrefix passed in the client options', async () => {
      const cache = makeCache({ keyPrefix: 'mine:' }, {});
      await cache.putRecord({ key: 'k', value: 1, ttlMilliseconds: TTL });
      expect(await storedKeys()).toEqual(['mine:k']);
      expect(await cache.listKeys('')).toEqual(['k']);
    });

    it("the pool's prefix wins over one in the options", async () => {
      const cache = makeCache(
        { keyPrefix: 'mine:' },
        { REDIS_KEY_PREFIX: APP_PREFIX }
      );
      await cache.putRecord({ key: 'k', value: 1, ttlMilliseconds: TTL });
      expect(await storedKeys()).toEqual([`${APP_PREFIX}k`]);
    });

    it('keeps an options prefix that is already inside the pool', async () => {
      const cache = makeCache(
        { keyPrefix: `${APP_PREFIX}orders:` },
        { REDIS_KEY_PREFIX: APP_PREFIX }
      );
      await cache.enqueueRecord('pending', { id: 7 });
      expect(await storedKeys()).toEqual([`${APP_PREFIX}orders:pending`]);
      expect(await cache.dequeueRecord('pending')).toEqual({ id: 7 });
    });
  });
});
