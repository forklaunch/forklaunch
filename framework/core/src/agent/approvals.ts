import type { TtlCache } from '../cache/interfaces/ttlCache.interface';

/**
 * Records which approvals were already decided, so a continuation can be
 * redeemed at most once.
 *
 * `claim` must be ONE atomic step: it answers `true` to the first caller for
 * an id and `false` to every later caller until `ttlMs` has passed, even when
 * calls arrive at the same instant on different copies of the app (Redis
 * `SET key 1 NX PX ttl`, or an insert under a unique constraint). A check
 * followed by a write is not enough: two copies would both pass. If it throws,
 * the decision is refused and nothing runs.
 */
export interface ApprovalStore {
  claim(id: string, ttlMs: number): boolean | Promise<boolean>;
}

/** The part of a `TtlCache` an approval store uses. */
export type ApprovalCache = Pick<TtlCache, 'putRecordIfAbsent'>;

export const DEFAULT_APPROVAL_STORE_MAX_ENTRIES = 100_000;

/**
 * An approval store in this process's memory.
 *
 * IMPORTANT: this is correct for ONE long-lived process only: tests, local
 * development, and an agent that always runs exactly one copy. Each copy of
 * the app has its own map, so with several copies an approval can be redeemed
 * once per copy, and a restart (including a scale-to-zero wake) forgets every
 * used approval that has not expired yet. Deployed agents should pass a shared
 * store: the app's Redis `TtlCache`, or an `ApprovalStore` over the database.
 *
 * Bounded, and it fails closed: when `maxEntries` unexpired approvals are held
 * it refuses new claims by throwing rather than forgetting old ones.
 */
export class InMemoryApprovalStore implements ApprovalStore {
  private readonly entries = new Map<string, number>();
  private readonly maxEntries: number;

  constructor(options: { maxEntries?: number } = {}) {
    this.maxEntries =
      typeof options.maxEntries === 'number' && options.maxEntries >= 1
        ? Math.floor(options.maxEntries)
        : DEFAULT_APPROVAL_STORE_MAX_ENTRIES;
  }

  /** Number of approvals currently held (expired ones may linger until swept). */
  get size(): number {
    return this.entries.size;
  }

  claim(id: string, ttlMs: number, nowMs: number = Date.now()): boolean {
    const expiresAt = this.entries.get(id);
    if (expiresAt !== undefined && expiresAt > nowMs) return false;
    if (this.entries.size >= this.maxEntries) {
      for (const [key, until] of this.entries)
        if (until <= nowMs) this.entries.delete(key);
      if (this.entries.size >= this.maxEntries)
        throw new Error('The in-memory approval store is full.');
    }
    this.entries.set(id, nowMs + Math.max(1, ttlMs));
    return true;
  }
}

/**
 * Uses one of the framework's `TtlCache` implementations (the Redis cache) as
 * an approval store shared by every copy of the app. The cache must implement
 * `putRecordIfAbsent` (Redis does, with `SET NX PX`); there is deliberately no
 * check-then-write fallback, because that would let two simultaneous posts of
 * one approval both run the tool.
 */
export function ttlCacheApprovalStore(
  cache: ApprovalCache,
  keyPrefix = 'agent-approval:'
): ApprovalStore {
  if (typeof cache?.putRecordIfAbsent !== 'function')
    throw new Error(
      'approvals.store needs an ApprovalStore ({ claim }) or a TtlCache that implements putRecordIfAbsent (the Redis cache does).'
    );
  return {
    async claim(id, ttlMs) {
      return (
        (await cache.putRecordIfAbsent!({
          key: `${keyPrefix}${id}`,
          value: 1,
          ttlMilliseconds: Math.max(1, Math.ceil(ttlMs))
        })) === true
      );
    }
  };
}

/** Accepts an `ApprovalStore` as is and wraps a `TtlCache` as one. */
export function resolveApprovalStore(
  configured: ApprovalStore | ApprovalCache
): ApprovalStore {
  if (typeof (configured as ApprovalStore)?.claim === 'function')
    return configured as ApprovalStore;
  return ttlCacheApprovalStore(configured as ApprovalCache);
}
