/**
 * Framework services that fork their own manager follow the fail-closed
 * tenant filter: a pass under a tenant binds that tenant as the filter's
 * parameter, and a pass with no tenant named is an explicit
 * `withoutTenantScope` opt-out rather than an implicit skip.
 */
import { describe, expect, it, vi } from 'vitest';
import { fp } from '../src/persistence/compliancePropertyBuilder';
import { defineComplianceEntity } from '../src/persistence/defineComplianceEntity';
import { getTenantScopeOptOutReason } from '../src/persistence/tenantFilter';
import {
  ComplianceDataService,
  type ComplianceOrm
} from '../src/services/complianceDataService';

defineComplianceEntity({
  name: 'FilterBoundNote',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    userId: fp.string().compliance('none'),
    body: fp.string().compliance('pii')
  }
});

const otel = {
  info: vi.fn(),
  warn: vi.fn(),
  error: vi.fn(),
  debug: vi.fn()
} as never;

function recordingOrm() {
  const finds: { filterTenant?: unknown; optOut?: string }[] = [];
  const fork = () => {
    let filterTenant: unknown;
    return {
      setFilterParams: (name: string, params: { tenantId: string }) => {
        if (name === 'tenant') filterTenant = params.tenantId;
      },
      find: async () => {
        finds.push({ filterTenant, optOut: getTenantScopeOptOutReason() });
        return [];
      },
      remove: () => undefined,
      flush: async () => undefined
    };
  };
  const metadata = {
    getAll: () =>
      new Map([
        [
          'FilterBoundNote',
          {
            className: 'FilterBoundNote',
            class: 'FilterBoundNote',
            properties: { id: {}, userId: {}, body: {} }
          }
        ]
      ])
  };
  return {
    finds,
    orm: {
      em: { fork },
      getMetadata: () => metadata
    } as unknown as ComplianceOrm
  };
}

describe('compliance services and the tenant filter', () => {
  it('binds each named tenant as the filter parameter', async () => {
    const { orm, finds } = recordingOrm();
    const service = new ComplianceDataService(orm, otel, {
      FilterBoundNote: 'userId'
    });
    await service.erase('user-1', { tenantIds: ['org-a', 'org-b'] });
    await service.export('user-1', { tenantIds: ['org-c'] });
    expect(finds).toEqual([
      { filterTenant: 'org-a', optOut: undefined },
      { filterTenant: 'org-b', optOut: undefined },
      { filterTenant: 'org-c', optOut: undefined }
    ]);
  });

  it('opts out explicitly when no tenant is named', async () => {
    const { orm, finds } = recordingOrm();
    const service = new ComplianceDataService(orm, otel, {
      FilterBoundNote: 'userId'
    });
    await service.erase('user-1');
    expect(finds).toHaveLength(1);
    expect(finds[0].filterTenant).toBeUndefined();
    expect(finds[0].optOut).toMatch(/no tenant named/);
    expect(getTenantScopeOptOutReason()).toBeUndefined();
  });
});
