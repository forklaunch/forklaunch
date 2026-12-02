import {
  defineComplianceEntity,
  fp,
  getEntityComplianceFields,
  type ResolvedEntity
} from '@forklaunch/core/persistence';
import { describe, expect, it } from 'vitest';
import '../persistence/entities';
import type {
  BaseCartEntities,
  BaseOrderEntities
} from '../domain/types/baseEcommerceEntity.types';

/**
 * A customer identifier names a person, so the base Cart and Order classify
 * `customerId` as pii, and an app's own entity can tag it pii or phi
 * (queryable or not) without breaking the base service constraints. Apps
 * generated while it was 'none' keep compiling.
 *
 * The type assertions below are checked by `tsc --noEmit` in this package's
 * build: a classification the base types reject fails the build.
 */

const PiiCart = defineComplianceEntity({
  name: 'CustomerIdPiiCart',
  properties: {
    id: fp.string().primary().compliance('none'),
    customerId: fp.string().nullable().compliance('pii'),
    status: fp.string().compliance('none'),
    items: fp
      .json<{ variantId: string; quantity: number }[]>()
      .compliance('none')
  }
});
const QueryablePhiCart = defineComplianceEntity({
  name: 'CustomerIdQueryablePhiCart',
  properties: {
    id: fp.string().primary().compliance('none'),
    customerId: fp.string().nullable().compliance('phi', { queryable: true }),
    status: fp.string().compliance('none'),
    items: fp
      .json<{ variantId: string; quantity: number }[]>()
      .compliance('none')
  }
});
const UnclassifiedCart = defineComplianceEntity({
  name: 'CustomerIdUnclassifiedCart',
  properties: {
    id: fp.string().primary().compliance('none'),
    customerId: fp.string().nullable().compliance('none'),
    status: fp.string().compliance('none'),
    items: fp
      .json<{ variantId: string; quantity: number }[]>()
      .compliance('none')
  }
});

type Accepts<Base, Entity> = Entity extends Base ? true : false;
type CartEntityConstraint = BaseCartEntities['CartMapper']['~entity'];
type OrderEntityConstraint = BaseOrderEntities['OrderMapper']['~entity'];

// Each line fails to compile if the base cart constraint rejects that tag.
const piiAccepted: Accepts<
  CartEntityConstraint,
  ResolvedEntity<(typeof PiiCart)['~entity']>
> = true;
const queryablePhiAccepted: Accepts<
  CartEntityConstraint,
  ResolvedEntity<(typeof QueryablePhiCart)['~entity']>
> = true;
const unclassifiedAccepted: Accepts<
  CartEntityConstraint,
  ResolvedEntity<(typeof UnclassifiedCart)['~entity']>
> = true;
// The order constraint loosens customerId the same way.
const orderCustomerId: OrderEntityConstraint['customerId'] = 'customer-1';

describe('customerId classification', () => {
  it('the base Cart and Order classify customerId as pii', () => {
    expect(getEntityComplianceFields('Cart')?.get('customerId')).toBe('pii');
    expect(getEntityComplianceFields('Order')?.get('customerId')).toBe('pii');
  });

  it('app entities may tag it pii, queryable phi, or (legacy) none', () => {
    expect([piiAccepted, queryablePhiAccepted, unclassifiedAccepted]).toEqual([
      true,
      true,
      true
    ]);
    expect(orderCustomerId).toBe('customer-1');
    expect(
      getEntityComplianceFields('CustomerIdPiiCart')?.get('customerId')
    ).toBe('pii');
  });
});
