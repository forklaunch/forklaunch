import { Migration } from '@mikro-orm/migrations';

export class Migration20261202173951 extends Migration {
  override name = 'Migration20261202173951';

  override up(): void | Promise<void> {
    this.addSql(`alter table "user" add "deleted_at" timestamptz null;`);
  }

  override down(): void | Promise<void> {
    this.addSql(`alter table "user" drop column "deleted_at";`);
  }
}
