import { sqlBaseProperties } from '@forklaunch/blueprint-core';
import { CartItemDto } from '@forklaunch/interfaces-ecommerce/types';
import {
  defineComplianceEntity,
  fp,
  RetentionDuration
} from '@forklaunch/core/persistence';

export const Cart = defineComplianceEntity({
  name: 'Cart',
  // A cart holds a customer identifier (pii). Abandoned carts are deleted a
  // year after they last changed; carts in use keep moving `updatedAt`.
  // Counting from `updatedAt` needs @forklaunch/core >= 4.4.0.
  retention: {
    duration: RetentionDuration.years(1),
    action: 'delete',
    from: 'updatedAt'
  },
  properties: {
    ...sqlBaseProperties,
    // Identifies the person who owns the cart, so it is personal data:
    // tagged 'pii' and encrypted at rest. Queryable, so a customer's carts
    // can still be found (data-subject export/erasure, "my cart" lookups):
    // `where: { customerId }` compares a blind index in `customer_id_idx`,
    // and the sealed value stays in `customer_id`. Rows written before this
    // was 'pii' hold plaintext and no index; run reencryptEncryptedColumns()
    // once to seal them and write their index.
    customerId: fp.string().nullable().compliance('pii', { queryable: true }),
    status: fp.string().compliance('none'),
    items: fp.json<CartItemDto[]>().compliance('none')
  }
});
