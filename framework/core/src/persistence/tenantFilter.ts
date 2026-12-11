import type { Dictionary, EntityManager, FilterDef } from '@mikro-orm/core';
import { AsyncLocalStorage } from 'node:async_hooks';

/**
 * The name used to register the tenant isolation filter.
 */
export const TENANT_FILTER_NAME = 'tenant';

/**
 * Thrown when a query touches a tenant-scoped entity and no tenant is bound.
 *
 * The tenant filter fails closed: with no tenant id it used to drop the
 * condition and return every tenant's rows. Bind a tenant
 * (`wrapEmWithTenantContext(em, tenantId)`, typically through the DI scope
 * context `{ tenantId }`), or, for work that is cross-tenant by design, wrap
 * it in `withoutTenantScope(reason, fn)`.
 */
export class MissingTenantContextError extends Error {
  readonly entityName: string;

  constructor(entityName: string) {
    super(
      `Tenant context required to query '${entityName}': no tenant id is bound. ` +
        `Bind one with wrapEmWithTenantContext(em, tenantId) (the DI scope ` +
        `context { tenantId }), or wrap deliberately cross-tenant work in ` +
        `withoutTenantScope('<reason>', fn).`
    );
    this.name = 'MissingTenantContextError';
    this.entityName = entityName;
  }
}

/*
 * Kept on globalThis so two copies of this module (CJS and ESM builds, or two
 * installed versions) share one opt-out, like the encryption context.
 */
const UNSCOPED_KEY = Symbol.for('forklaunch.persistence.tenantScopeOptOut');
const unscopedStore: AsyncLocalStorage<{ reason: string }> = ((
  globalThis as Record<symbol, unknown>
)[UNSCOPED_KEY] ??= new AsyncLocalStorage<{
  reason: string;
}>()) as AsyncLocalStorage<{ reason: string }>;

/**
 * Run `fn` with the tenant filter's fail-closed check turned off: queries on
 * tenant-scoped entities inside it that have no tenant bound return rows from
 * every tenant instead of throwing `MissingTenantContextError`.
 *
 * This is the explicit, searchable opt-out for work that is cross-tenant by
 * design: startup, migrations-adjacent bootstrapping, background jobs that
 * resolve the tenant per row, auth libraries (better-auth) that look users up
 * before a tenant is known. Say why in `reason`; it is required.
 *
 * A tenant that *is* bound still applies inside `fn`: the opt-out only covers
 * the "no tenant" case. Use `getSuperAdminContext(em)` to read across tenants
 * while one is bound.
 *
 * The opt-out follows the async context of `fn` (it is an
 * `AsyncLocalStorage.run`), so it covers everything `fn` awaits and nothing
 * that runs after it returns.
 */
export function withoutTenantScope<T>(reason: string, fn: () => T): T {
  if (typeof reason !== 'string' || reason.trim().length === 0) {
    throw new Error('withoutTenantScope requires a non-empty reason');
  }
  return unscopedStore.run({ reason }, fn);
}

/**
 * The reason passed to the innermost active `withoutTenantScope`, or
 * `undefined` outside one.
 */
export function getTenantScopeOptOutReason(): string | undefined {
  return unscopedStore.getStore()?.reason;
}

/**
 * Creates the tenant filter definition.
 *
 * The filter adds `WHERE <column> = :tenantId` to all queries
 * on entities that have the configured tenant column (or its relation).
 * Entities without the property are unaffected (empty condition).
 *
 * It fails closed: a query on a tenant-scoped entity with no tenant id bound
 * throws `MissingTenantContextError`, unless it runs inside
 * `withoutTenantScope(reason, fn)` or through `getSuperAdminContext(em)`.
 *
 * @param column - The entity property name used for tenant isolation.
 *                 Defaults to `'organizationId'`. The relation name
 *                 (without `Id` suffix) is also checked.
 */
export function createTenantFilterDef(
  column: string = 'organizationId',
  relationName?: string
): FilterDef {
  const relation = relationName ?? column.replace(/Id$/, '');
  return {
    name: TENANT_FILTER_NAME,
    cond(
      args: Dictionary,
      _type: 'read' | 'update' | 'delete',
      em: EntityManager,
      _options?: unknown,
      entityName?: string
    ) {
      if (!entityName) {
        return {};
      }

      const tenantProperty = tenantPropertyOf(em, entityName, column, relation);
      if (tenantProperty == null) {
        // Not a tenant-scoped entity (or not one this ORM knows): unaffected.
        return {};
      }

      if (args?.tenantId) {
        return { [tenantProperty]: args.tenantId };
      }

      // No tenant bound. Fail closed unless the caller opted out explicitly.
      if (getTenantScopeOptOutReason() != null) {
        return {};
      }
      throw new MissingTenantContextError(entityName);
    },
    default: true,
    // `false` so the filter still runs (and can throw) with no params set.
    args: false
  };
}

/**
 * Bind `tenantId` as the tenant filter's parameter on a forked manager, when
 * there is one. Used by framework services that fork their own manager for
 * per-tenant passes (retention, compliance erase/export).
 */
export function bindTenantFilter(em: unknown, tenantId: string | undefined) {
  if (
    tenantId &&
    em != null &&
    typeof (em as { setFilterParams?: unknown }).setFilterParams === 'function'
  ) {
    (
      em as { setFilterParams(name: string, params: Dictionary): void }
    ).setFilterParams(TENANT_FILTER_NAME, { tenantId });
  }
}

/** The property the filter constrains for `entityName`, if it is tenant-scoped. */
function tenantPropertyOf(
  em: EntityManager,
  entityName: string,
  column: string,
  relation: string
): string | undefined {
  let properties: Record<string, unknown> | undefined;
  try {
    properties = em.getMetadata().getByClassName(entityName, false)
      ?.properties as Record<string, unknown> | undefined;
  } catch {
    // Entity not found in metadata: not tenant-scoped.
    return undefined;
  }
  if (!properties) return undefined;
  if (properties[column] != null) return column;
  if (relation !== column && properties[relation] != null) return relation;
  return undefined;
}

/**
 * Registers the global tenant isolation filter on the ORM's entity manager.
 * Call this once at application bootstrap after `MikroORM.init()`.
 *
 * After calling this, every fork of the EM will inherit the filter.
 * Set the tenant ID per-request via:
 *
 * ```ts
 * em.setFilterParams('tenant', { tenantId: 'org-123' });
 * ```
 */
export function setupTenantFilter(
  orm: {
    em: Pick<EntityManager, 'addFilter'>;
  },
  config: {
    /** Entity property name used for tenant isolation. Defaults to `'organizationId'`. */
    column?: string;
    /** Relation property name if different from column without 'Id' suffix. E.g., if column is 'orgId' but relation is 'parentOrg'. */
    relation?: string;
    logger?: { info: (msg: string, ...args: unknown[]) => void };
  } = {}
): void {
  orm.em.addFilter(createTenantFilterDef(config.column, config.relation));
  (config.logger ?? console).info(
    `[compliance] Tenant isolation filter registered on column '${config.column ?? 'organizationId'}'`
  );
}

/**
 * Returns a forked EntityManager with the tenant filter disabled.
 *
 * Use this only from code paths that have verified super-admin permissions.
 * Queries executed through the returned EM will return cross-tenant data.
 */
export function getSuperAdminContext(
  em: Pick<EntityManager, 'fork'>
): ReturnType<EntityManager['fork']> {
  const forked = em.fork();
  forked.setFilterParams(TENANT_FILTER_NAME, { tenantId: undefined });
  // Disable the filter by passing false for the filter in each query isn't
  // sufficient globally; instead we add the filter with enabled = false.
  // The cleanest way is to re-add the filter as disabled on this fork.
  forked.addFilter({
    name: TENANT_FILTER_NAME,
    cond: {},
    default: false
  });
  return forked;
}
