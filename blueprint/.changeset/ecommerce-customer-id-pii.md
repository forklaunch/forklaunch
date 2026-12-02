---
'@forklaunch/implementation-ecommerce-base': minor
---

`Cart.customerId` and `Order.customerId` are personal data. The base entities now classify them `compliance('pii', { queryable: true })`, and the base service constraints (`BaseCartEntities`, `BaseOrderEntities`) accept an app entity that tags `customerId` as pii or phi (queryable or not), or `'none'` for apps generated before this. Before, the constraint fixed it to a plain string, so tagging it caused type errors. The ecommerce blueprint's own Cart and Order now tag it queryable pii, with a migration that adds `customer_id_idx`. Existing rows keep their plaintext until `reencryptEncryptedColumns()` seals them and writes their index.
