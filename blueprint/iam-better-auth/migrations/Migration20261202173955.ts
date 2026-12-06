import { Migration } from '@mikro-orm/migrations';

export class Migration20261202173955 extends Migration {
  override name = 'Migration20261202173955';

  override up(): void | Promise<void> {
    this.addSql(
      `alter table "session" drop constraint "session_user_id_foreign";`
    );

    this.addSql(
      `alter table "account" drop constraint "account_user_id_foreign";`
    );

    this.addSql(`alter table "user" add "deleted_at" timestamptz null;`);

    this.addSql(
      `alter table "session" add constraint "session_user_id_foreign" foreign key ("user_id") references "user" ("id") on delete cascade;`
    );

    this.addSql(
      `alter table "account" add constraint "account_user_id_foreign" foreign key ("user_id") references "user" ("id") on delete cascade;`
    );
  }

  override down(): void | Promise<void> {
    this.addSql(
      `alter table "account" drop constraint "account_user_id_foreign";`
    );

    this.addSql(
      `alter table "session" drop constraint "session_user_id_foreign";`
    );

    this.addSql(
      `alter table "account" add constraint "account_user_id_foreign" foreign key ("user_id") references "user" ("id");`
    );

    this.addSql(
      `alter table "session" add constraint "session_user_id_foreign" foreign key ("user_id") references "user" ("id");`
    );

    this.addSql(`alter table "user" drop column "deleted_at";`);
  }
}
