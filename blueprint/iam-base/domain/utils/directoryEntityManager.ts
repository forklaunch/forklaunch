import {
  getSuperAdminContext,
  TENANT_FILTER_NAME
} from '@forklaunch/core/persistence';
import type { EntityManager } from '@mikro-orm/core';

/**
 * Directory lookups can precede organization resolution. Controllers check
 * the target organization against the session. Keep a tenant already bound
 * by the caller, including one inherited through an ORM fork.
 */
export function directoryEntityManager(
  em: EntityManager,
  context?: { tenantId?: string }
): EntityManager {
  if (
    context?.tenantId !== undefined ||
    em.getFilterParams(TENANT_FILTER_NAME)?.tenantId !== undefined
  )
    return em;

  // The directory has its own filter settings. Its writes must still
  // commit or roll back with the transaction that resolved this service.
  // forklaunch-tenancy: allow IAM directory lookups before organization resolution with controller authorization
  return getSuperAdminContext({
    fork: () => em.fork({ keepTransactionContext: true })
  }) as EntityManager;
}
