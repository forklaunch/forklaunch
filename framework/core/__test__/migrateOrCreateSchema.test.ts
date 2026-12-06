import { Migration } from '@mikro-orm/migrations';
import { describe, expect, it } from 'vitest';
import {
  captureMigrationSql,
  tablesCreatedByInitialMigration
} from '../src/persistence/migrateOrCreateSchema';

describe('tablesCreatedByInitialMigration', () => {
  it('lists the tables of a MikroORM initial migration (postgres)', () => {
    expect(
      tablesCreatedByInitialMigration([
        `create table "records_record" ("id" uuid not null, "title" text not null, constraint "records_record_pkey" primary key ("id"))`,
        `create index "records_record_title_index" on "records_record" ("title")`,
        `create table "app_x"."records_note" ("id" uuid not null, "record_id" uuid not null)`,
        `alter table "app_x"."records_note" add constraint "records_note_record_id_foreign" foreign key ("record_id") references "records_record" ("id")`
      ])
    ).toEqual([
      { name: 'records_record' },
      { schema: 'app_x', name: 'records_note' }
    ]);
  });

  it('understands mysql, mssql and unquoted identifiers', () => {
    expect(
      tablesCreatedByInitialMigration([
        'set names utf8mb4',
        'create table `records_record` (`id` varchar(36) not null) default character set utf8mb4 engine = InnoDB',
        'alter table `records_record` add index `records_record_title_index`(`title`)',
        'create table [dbo].[records_note] ([id] uniqueidentifier not null)',
        'create table if not exists plain_table (id int)'
      ])
    ).toEqual([
      { name: 'records_record' },
      { schema: 'dbo', name: 'records_note' },
      { name: 'plain_table' }
    ]);
  });

  it('refuses anything that changes or drops existing schema or data', () => {
    for (const statement of [
      'alter table "records_record" add column "body" text null',
      'alter table "records_record" drop column "title"',
      'drop table "records_record"',
      `insert into "records_record" ("id") values ('x')`,
      'update "records_record" set "title" = \'x\''
    ]) {
      expect(
        tablesCreatedByInitialMigration([
          'create table "records_record" ("id" uuid not null)',
          statement
        ])
      ).toBeUndefined();
    }
  });

  it('refuses a migration that creates no table', () => {
    expect(
      tablesCreatedByInitialMigration([
        'create index "a_index" on "records_record" ("title")'
      ])
    ).toBeUndefined();
  });
});

describe('captureMigrationSql', () => {
  it('captures addSql statements without touching a database', async () => {
    class Initial extends Migration {
      override async up() {
        this.addSql(
          'create table "records_record" ("id" uuid not null);\ncreate index "i" on "records_record" ("id");'
        );
        this.addSql(
          '-- comment\nalter table "records_record" add constraint "c" unique ("id");'
        );
      }
    }
    expect(await captureMigrationSql({ class: Initial }, {}, {})).toEqual([
      'create table "records_record" ("id" uuid not null)',
      'create index "i" on "records_record" ("id")',
      'alter table "records_record" add constraint "c" unique ("id")'
    ]);
  });

  it('gives up on a migration that runs queries itself', async () => {
    class Data extends Migration {
      override async up() {
        await this.execute('select 1');
      }
    }
    expect(await captureMigrationSql(Data, {}, {})).toBeUndefined();
  });
});
