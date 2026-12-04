import type {
  CompliantField,
  EncryptedComplianceLevel,
  ResolvedEntity
} from '@forklaunch/core/persistence';
import {
  Cart,
  Inventory,
  Order,
  Payment,
  Product,
  Variant
} from '../../persistence/entities';

/**
 * A customer identifier names a person, so the base entities classify it
 * pii. The service types accept any classification an app gives it: pii or
 * phi (queryable or not), or 'none' for apps generated before it was
 * personal data. The base services never read it; only app mappers do.
 */
export type CustomerIdentifier =
  | string
  | CompliantField<string, EncryptedComplianceLevel, boolean>
  | null
  | undefined;

type WithCustomerIdentifier<Entity> = Omit<Entity, 'customerId'> & {
  customerId?: CustomerIdentifier;
};

// product entity types
export type BaseProductEntities = {
  ProductMapper: { '~entity': ResolvedEntity<(typeof Product)['~entity']> };
  CreateProductMapper: {
    '~entity': ResolvedEntity<(typeof Product)['~entity']>;
  };
  UpdateProductMapper: {
    '~entity': ResolvedEntity<(typeof Product)['~entity']>;
  };
};

// variant entity types
export type BaseVariantEntities = {
  VariantMapper: { '~entity': ResolvedEntity<(typeof Variant)['~entity']> };
  CreateVariantMapper: {
    '~entity': ResolvedEntity<(typeof Variant)['~entity']>;
  };
  UpdateVariantMapper: {
    '~entity': ResolvedEntity<(typeof Variant)['~entity']>;
  };
};

// inventory entity types
export type BaseInventoryEntities = {
  InventoryMapper: { '~entity': ResolvedEntity<(typeof Inventory)['~entity']> };
  CreateInventoryMapper: {
    '~entity': ResolvedEntity<(typeof Inventory)['~entity']>;
  };
  UpdateInventoryMapper: {
    '~entity': ResolvedEntity<(typeof Inventory)['~entity']>;
  };
};

// cart entity types
type BaseCartEntity = WithCustomerIdentifier<
  ResolvedEntity<(typeof Cart)['~entity']>
>;
export type BaseCartEntities = {
  CartMapper: { '~entity': BaseCartEntity };
  CreateCartMapper: { '~entity': BaseCartEntity };
  UpdateCartMapper: { '~entity': BaseCartEntity };
};

// order entity types
type BaseOrderEntity = WithCustomerIdentifier<
  ResolvedEntity<(typeof Order)['~entity']>
>;
export type BaseOrderEntities = {
  OrderMapper: { '~entity': BaseOrderEntity };
  CreateOrderMapper: { '~entity': BaseOrderEntity };
  UpdateOrderMapper: { '~entity': BaseOrderEntity };
};

// payment entity types
export type BasePaymentEntities = {
  PaymentMapper: { '~entity': ResolvedEntity<(typeof Payment)['~entity']> };
  CreatePaymentMapper: {
    '~entity': ResolvedEntity<(typeof Payment)['~entity']>;
  };
};
