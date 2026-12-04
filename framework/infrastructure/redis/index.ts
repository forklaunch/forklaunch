import { safeParse, safeStringify } from '@forklaunch/common';
import {
  type ComplianceContext,
  TtlCache,
  TtlCacheRecord
} from '@forklaunch/core/cache';
import {
  evaluateTelemetryOptions,
  MetricsDefinition,
  OpenTelemetryCollector,
  TelemetryOptions
} from '@forklaunch/core/http';
import { type FieldEncryptor } from '@forklaunch/core/persistence';
import { createClient, RedisClientOptions } from 'redis';

/**
 * Type representing a raw reply from Redis commands.
 * Can be a string, number, Buffer, null, undefined, or array of raw replies.
 */
type RedisCommandRawReply =
  string | number | Buffer | null | undefined | Array<RedisCommandRawReply>;

// v4 is the randomized, stamped envelope native (Rust) writers produce.
const ENCRYPTED_PREFIXES = ['v1:', 'v2:', 'v3:', 'v4:'] as const;

function isEncrypted(value: string): boolean {
  return ENCRYPTED_PREFIXES.some((p) => value.startsWith(p));
}

/**
 * Options for configuring encryption on the Redis cache.
 * Required — every consumer must explicitly configure encryption.
 */
export interface RedisCacheEncryptionOptions {
  /** The FieldEncryptor instance to use for encrypting cache values. */
  encryptor: FieldEncryptor;
}

/** Env vars the platform sets for an app on a shared (partitioned) Redis. */
const KEY_PREFIX_VARS = [
  'REDIS_KEY_PREFIX',
  'FORKLAUNCH_REDIS_KEY_PREFIX'
] as const;

/**
 * The app's key prefix on a shared Redis, without a trailing separator, or
 * undefined on a dedicated cache (local Redis, own ElastiCache).
 *
 * On a shared pool each app is an ACL user whose key pattern is
 * `~<prefix>:*`; a key outside it is answered NOPERM. The platform passes the
 * prefix as `REDIS_KEY_PREFIX` (`FORKLAUNCH_REDIS_KEY_PREFIX` is the same
 * value under the platform's own name).
 */
/** `value` trimmed, with any trailing `:` separators removed. */
function bareKeyPrefix(value: string): string {
  let end = value.length;
  while (end > 0 && value[end - 1] === ':') end--;
  return value.slice(0, end);
}

export function redisKeyPrefix(
  env: Record<string, string | undefined> = process.env
): string | undefined {
  for (const name of KEY_PREFIX_VARS) {
    const value = bareKeyPrefix(env[name]?.trim() ?? '');
    if (value) return value;
  }
  return undefined;
}

/** Options beyond the Redis client's own. */
export interface RedisTtlCacheOptions {
  /**
   * Prefix for every key and queue name, joined with `:`. Defaults to the
   * platform's `REDIS_KEY_PREFIX`, so an app on a shared Redis stays inside
   * its namespace without configuring anything. Pass `''` to turn it off.
   */
  keyPrefix?: string;
}

/**
 * Class representing a Redis-based TTL (Time-To-Live) cache.
 * Implements the TtlCache interface to provide caching functionality with automatic expiration.
 *
 * Encryption is activated per-operation when a `compliance` context is provided.
 * Without it, values are stored and read as plaintext.
 */
export class RedisTtlCache implements TtlCache {
  private client;
  private telemetryOptions;
  private encryptor?: FieldEncryptor;
  /** `<prefix>:` or '' — every key and queue name the client sees starts with it. */
  private readonly keyPrefix: string;

  /**
   * Creates an instance of RedisTtlCache.
   *
   * @param {number} ttlMilliseconds - The default Time-To-Live in milliseconds for cache entries
   * @param {OpenTelemetryCollector<MetricsDefinition>} openTelemetryCollector - Collector for OpenTelemetry metrics
   * @param {RedisClientOptions} options - Configuration options for the Redis client
   * @param {TelemetryOptions} telemetryOptions - Configuration options for telemetry
   * @param {RedisCacheEncryptionOptions} encryption - Encryption configuration
   * @param {RedisTtlCacheOptions} [cacheOptions] - Key prefix (defaults to the platform's `REDIS_KEY_PREFIX`)
   */
  constructor(
    private ttlMilliseconds: number,
    private openTelemetryCollector: OpenTelemetryCollector<MetricsDefinition>,
    options: RedisClientOptions,
    telemetryOptions: TelemetryOptions,
    encryption: RedisCacheEncryptionOptions,
    cacheOptions: RedisTtlCacheOptions = {}
  ) {
    const prefix = bareKeyPrefix(
      (cacheOptions.keyPrefix ?? redisKeyPrefix() ?? '').trim()
    );
    this.keyPrefix = prefix ? `${prefix}:` : '';
    this.telemetryOptions = evaluateTelemetryOptions(telemetryOptions);
    this.client = createClient(options);
    this.encryptor = encryption.encryptor;
    if (this.telemetryOptions.enabled.logging) {
      this.client.on('error', (err) => this.openTelemetryCollector.error(err));
      this.client.connect().catch(this.openTelemetryCollector.error);
    }
  }

  // ---------------------------------------------------------------------------
  // Key prefix — callers use bare keys; Redis only ever sees prefixed ones
  // ---------------------------------------------------------------------------

  private withPrefix(key: string): string {
    return this.keyPrefix + key;
  }

  private withoutPrefix(key: string): string {
    return this.keyPrefix && key.startsWith(this.keyPrefix)
      ? key.slice(this.keyPrefix.length)
      : key;
  }

  /** Prefixed keys for a key list, or every key under a (bare) key prefix. */
  private async resolveKeys(
    keysOrPrefix: string[] | string
  ): Promise<string[]> {
    return Array.isArray(keysOrPrefix)
      ? keysOrPrefix.map((key) => this.withPrefix(key))
      : this.scanKeys(this.withPrefix(keysOrPrefix));
  }

  /**
   * Every key starting with `prefix` (already prefixed), via SCAN. KEYS is in
   * Redis's `@dangerous` category, which shared-pool ACLs deny, and it blocks
   * the server while it walks the whole keyspace.
   */
  private async scanKeys(prefix: string): Promise<string[]> {
    const keys = new Set<string>();
    for await (const batch of this.client.scanIterator({
      // same glob semantics KEYS had: the caller's prefix may itself be a pattern
      MATCH: `${prefix}*`,
      COUNT: 500
    })) {
      for (const key of batch) keys.add(String(key));
    }
    return [...keys];
  }

  // ---------------------------------------------------------------------------
  // Encryption helpers — only active when compliance context is provided
  // ---------------------------------------------------------------------------

  private encryptValue(
    serialized: string,
    compliance?: ComplianceContext
  ): string {
    if (!compliance || !this.encryptor) return serialized;
    return (
      this.encryptor.encrypt(serialized, compliance.tenantId) ?? serialized
    );
  }

  private decryptValue(value: string, compliance?: ComplianceContext): string {
    if (!compliance || !this.encryptor) return value;
    if (!isEncrypted(value)) return value;
    // If a value is encrypted but we cannot decrypt it, treat the entry as
    // unreadable rather than returning the ciphertext. Returning the raw
    // bytes lets callers (e.g. cache services that JSON.parse the result)
    // surface garbage as if it were a successful read, masking key/tenant
    // mismatches and corrupting downstream consumers. Throwing forces the
    // caller's catch path (cache miss) to run.
    let decrypted: string | null;
    try {
      decrypted = this.encryptor.decrypt(value, compliance.tenantId);
    } catch (err) {
      throw new Error(
        `Redis: failed to decrypt value for tenant ${compliance.tenantId}: ${err instanceof Error ? err.message : String(err)}`,
        { cause: err }
      );
    }
    if (decrypted === null) {
      throw new Error(
        `Redis: encrypted value for tenant ${compliance.tenantId} could not be decrypted (null result)`
      );
    }
    return decrypted;
  }

  private parseValue<T>(
    value: RedisCommandRawReply,
    compliance?: ComplianceContext
  ): T {
    if (value == null) {
      return null as T;
    }

    if (Array.isArray(value)) {
      return value.map((v) => this.parseValue<T>(v, compliance)) as T;
    }

    if (Buffer.isBuffer(value)) {
      return value.toJSON() as T;
    }

    switch (typeof value) {
      case 'object':
      case 'string':
        return safeParse(this.decryptValue(String(value), compliance)) as T;
      case 'number':
        return value as T;
    }
  }

  // ---------------------------------------------------------------------------
  // TtlCache implementation
  // ---------------------------------------------------------------------------

  async putRecord<T>(
    { key, value, ttlMilliseconds = this.ttlMilliseconds }: TtlCacheRecord<T>,
    compliance?: ComplianceContext
  ): Promise<void> {
    if (this.telemetryOptions.enabled.logging) {
      this.openTelemetryCollector.info(`Putting record into cache: ${key}`);
    }
    await this.client.set(
      this.withPrefix(key),
      this.encryptValue(safeStringify(value), compliance),
      { PX: ttlMilliseconds }
    );
  }

  /**
   * Atomic set-if-absent with expiry (`SET key value NX PX ttl`). Answers
   * `true` only for the first writer of the key.
   */
  async putRecordIfAbsent<T>(
    { key, value, ttlMilliseconds = this.ttlMilliseconds }: TtlCacheRecord<T>,
    compliance?: ComplianceContext
  ): Promise<boolean> {
    if (this.telemetryOptions.enabled.logging) {
      this.openTelemetryCollector.info(
        `Putting record into cache if absent: ${key}`
      );
    }
    const result = await this.client.set(
      this.withPrefix(key),
      this.encryptValue(safeStringify(value), compliance),
      { PX: ttlMilliseconds, NX: true }
    );
    return result === 'OK';
  }

  async putBatchRecords<T>(
    cacheRecords: TtlCacheRecord<T>[],
    compliance?: ComplianceContext
  ): Promise<void> {
    const multiCommand = this.client.multi();
    for (const { key, value, ttlMilliseconds } of cacheRecords) {
      multiCommand.set(
        this.withPrefix(key),
        this.encryptValue(safeStringify(value), compliance),
        { PX: ttlMilliseconds || this.ttlMilliseconds }
      );
    }
    await multiCommand.exec();
  }

  async enqueueRecord<T>(
    queueName: string,
    value: T,
    compliance?: ComplianceContext
  ): Promise<void> {
    await this.client.lPush(
      this.withPrefix(queueName),
      this.encryptValue(safeStringify(value), compliance)
    );
  }

  async enqueueBatchRecords<T>(
    queueName: string,
    values: T[],
    compliance?: ComplianceContext
  ): Promise<void> {
    const multiCommand = this.client.multi();
    for (const value of values) {
      multiCommand.lPush(
        this.withPrefix(queueName),
        this.encryptValue(safeStringify(value), compliance)
      );
    }
    await multiCommand.exec();
  }

  async deleteRecord(cacheRecordKey: string): Promise<void> {
    await this.client.del(this.withPrefix(cacheRecordKey));
  }

  async deleteBatchRecords(cacheRecordKeys: string[]): Promise<void> {
    const multiCommand = this.client.multi();
    for (const key of cacheRecordKeys) {
      multiCommand.del(this.withPrefix(key));
    }
    await multiCommand.exec();
  }

  async dequeueRecord<T>(
    queueName: string,
    compliance?: ComplianceContext
  ): Promise<T> {
    const value = await this.client.rPop(this.withPrefix(queueName));
    if (value === null) {
      throw new Error(`Queue is empty: ${queueName}`);
    }
    return safeParse(this.decryptValue(value, compliance)) as T;
  }

  async dequeueBatchRecords<T>(
    queueName: string,
    pageSize: number,
    compliance?: ComplianceContext
  ): Promise<T[]> {
    const multiCommand = this.client.multi();
    for (let i = 0; i < pageSize; i++) {
      multiCommand.rPop(this.withPrefix(queueName));
    }
    const values = await multiCommand.exec();
    return values
      .map((value) =>
        // node-redis hands back `ReplyUnion`, while the parse/serialize helpers
        // are typed against `RedisCommandRawReply`. The two unions describe the
        // same wire values but share no member, so TypeScript sees no overlap.
        this.parseValue<T>(value as unknown as RedisCommandRawReply, compliance)
      )
      .filter(Boolean);
  }

  async readRecord<T>(
    cacheRecordKey: string,
    compliance?: ComplianceContext
  ): Promise<TtlCacheRecord<T>> {
    const [value, ttl] = await this.client
      .multi()
      .get(this.withPrefix(cacheRecordKey))
      .ttl(this.withPrefix(cacheRecordKey))
      .exec();
    if (value === null) {
      throw new Error(`Record not found for key: ${cacheRecordKey}`);
    }

    return {
      key: cacheRecordKey,
      value: this.parseValue<T>(
        // node-redis hands back `ReplyUnion`, while the parse/serialize helpers
        // are typed against `RedisCommandRawReply`. The two unions describe the
        // same wire values but share no member, so TypeScript sees no overlap.
        value as unknown as RedisCommandRawReply,
        compliance
      ),
      ttlMilliseconds:
        this.parseValue<number>(
          ttl as unknown as RedisCommandRawReply,
          compliance
        ) * 1000
    };
  }

  async readBatchRecords<T>(
    cacheRecordKeysOrPrefix: string[] | string,
    compliance?: ComplianceContext
  ): Promise<TtlCacheRecord<T>[]> {
    const keys = await this.resolveKeys(cacheRecordKeysOrPrefix);
    const multiCommand = this.client.multi();
    for (const key of keys) {
      multiCommand.get(key);
      multiCommand.ttl(key);
    }
    const values = await multiCommand.exec();
    return values.reduce<TtlCacheRecord<T>[]>((acc, value, index) => {
      if (index % 2 === 0) {
        const maybeValue = this.parseValue<T>(
          // `ReplyUnion` and `RedisCommandRawReply` name the same wire values
          // through disjoint unions, so neither is assignable to the other.
          value as unknown as RedisCommandRawReply,
          compliance
        );
        const ttl = this.parseValue<number>(
          values[index + 1] as unknown as RedisCommandRawReply,
          compliance
        );
        if (maybeValue && ttl) {
          acc.push({
            key: this.withoutPrefix(keys[index / 2]),
            value: maybeValue,
            ttlMilliseconds: ttl * 1000
          });
        }
      }
      return acc;
    }, []);
  }

  async listKeys(pattern_prefix: string): Promise<string[]> {
    const keys = await this.scanKeys(this.withPrefix(pattern_prefix));
    return keys.map((key) => this.withoutPrefix(key));
  }

  async peekRecord(cacheRecordKey: string): Promise<boolean> {
    const result = await this.client.exists(this.withPrefix(cacheRecordKey));
    return result === 1;
  }

  async peekBatchRecords(
    cacheRecordKeysOrPrefix: string[] | string
  ): Promise<boolean[]> {
    const keys = await this.resolveKeys(cacheRecordKeysOrPrefix);
    const multiCommand = this.client.multi();
    for (const key of keys) {
      multiCommand.exists(key);
    }
    const results = await multiCommand.exec();
    return results.map((result) => (result as unknown as number) === 1);
  }

  async peekQueueRecord<T>(
    queueName: string,
    compliance?: ComplianceContext
  ): Promise<T> {
    // Queues use lPush + rPop, so the next item to dequeue lives at the
    // tail of the list, not the head. Reading lRange(0, 0) would return the
    // most-recently-pushed item — the opposite of dequeue order.
    const value = await this.client.lRange(this.withPrefix(queueName), -1, -1);
    return this.parseValue<T>(value[0], compliance);
  }

  async peekQueueRecords<T>(
    queueName: string,
    pageSize: number,
    compliance?: ComplianceContext
  ): Promise<T[]> {
    // Tail-relative range: the last `pageSize` items, where the very last
    // item is the next to be dequeued. Redis returns them in list order
    // (oldest-tail-end first), so reverse to put next-to-dequeue first.
    const values = await this.client.lRange(
      this.withPrefix(queueName),
      -pageSize,
      -1
    );
    if (values.length === 0) return [];
    return values
      .reverse()
      .map((value) => this.parseValue<T>(value, compliance))
      .filter(Boolean);
  }

  async disconnect(): Promise<void> {
    await this.client.quit();
  }

  /** The prefix (with its trailing `:`) applied to every key, or ''. */
  getKeyPrefix(): string {
    return this.keyPrefix;
  }

  getTtlMilliseconds(): number {
    return this.ttlMilliseconds;
  }

  /**
   * The raw node-redis client. Commands sent through it bypass the key
   * prefix: on a shared Redis, prefix keys with `getKeyPrefix()` yourself.
   */
  getClient(): typeof this.client {
    return this.client;
  }
}
