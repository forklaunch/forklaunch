import { Migration } from '@mikro-orm/migrations';

export class Migration20261202173020 extends Migration {
  override name = 'Migration20261202173020';

  override up(): void | Promise<void> {
    // Cart.customerId and Order.customerId are now queryable pii. The sealed
    // value stays in "customer_id"; "customer_id_idx" holds the blind index
    // that `where: { customerId }` compares. Rows written before this hold
    // plaintext in "customer_id" and no index: run reencryptEncryptedColumns()
    // once to seal them and fill the index (until then they still read, but
    // a lookup by customerId does not find them).
    this.addSql(`alter table "cart" add "customer_id_idx" text null;`);

    this.addSql(`alter table "order" add "customer_id_idx" text null;`);
  }

  override down(): void | Promise<void> {
    this.addSql(`alter table "cart" drop column "customer_id_idx";`);

    this.addSql(`alter table "order" drop column "customer_id_idx";`);
  }
}
