import { afterEach, describe, expect, it, vi } from 'vitest';

/**
 * forklaunch#197. The package is built with `--no-splitting`, so
 * `complianceTypes.ts` and `encryptedType.ts` are inlined into BOTH the
 * `persistence` and `services` bundles. Each bundle is a separate module
 * instance. `vi.resetModules()` reproduces that here: the second import is a
 * fresh copy of the module, exactly like the second bundle.
 *
 * With module-scoped Maps, `defineComplianceEntity` (persistence) registered
 * into one Map and `RetentionService` (services) read another, so retention
 * enforcement always saw zero policies.
 */
async function freshCopy<T>(path: string): Promise<T> {
  vi.resetModules();
  return (await import(path)) as T;
}

type ComplianceTypes = typeof import('../src/persistence/complianceTypes');
type EncryptedType = typeof import('../src/persistence/encryptedType');

describe('compliance registries are shared across bundle copies (#197)', () => {
  afterEach(() => {
    vi.resetModules();
  });

  it('a retention policy registered in one copy is visible in another', async () => {
    const persistenceCopy = await freshCopy<ComplianceTypes>(
      '../src/persistence/complianceTypes'
    );
    persistenceCopy.registerEntityRetention('Bundle197Entity', {
      duration: 'P30D',
      action: 'delete'
    });

    const servicesCopy = await freshCopy<ComplianceTypes>(
      '../src/persistence/complianceTypes'
    );
    expect(servicesCopy).not.toBe(persistenceCopy);
    expect(
      servicesCopy.getAllRetentionPolicies().get('Bundle197Entity')
    ).toEqual({ duration: 'P30D', action: 'delete' });
    expect(servicesCopy.getEntityRetention('Bundle197Entity')).toBeDefined();
  });

  it('compliance fields and user-id fields are shared too', async () => {
    const a = await freshCopy<ComplianceTypes>(
      '../src/persistence/complianceTypes'
    );
    a.registerEntityCompliance(
      'Bundle197Fields',
      new Map([['email', 'pii' as const]])
    );
    a.registerEntityUserIdField('Bundle197Fields', 'ownerId');

    const b = await freshCopy<ComplianceTypes>(
      '../src/persistence/complianceTypes'
    );
    expect(b.getComplianceMetadata('Bundle197Fields', 'email')).toBe('pii');
    expect(b.getEntityUserIdField('Bundle197Fields')).toBe('ownerId');
  });

  it('a tenant bound by one copy is seen by the other copy', async () => {
    const services = await freshCopy<EncryptedType>(
      '../src/persistence/encryptedType'
    );
    const persistence = await freshCopy<EncryptedType>(
      '../src/persistence/encryptedType'
    );
    expect(persistence).not.toBe(services);

    const seen = services.withEncryptionContext('tenant-197', () =>
      persistence.getBoundTenantId()
    );
    expect(seen).toBe('tenant-197');
  });
});
