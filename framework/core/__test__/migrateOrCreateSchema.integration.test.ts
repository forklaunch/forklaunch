import { type Constructor, EntitySchema, MikroORM } from '@mikro-orm/core';
import { LibSqlDriver } from '@mikro-orm/libsql';
import { Migration, Migrator } from '@mikro-orm/migrations';
import { PostgreSqlDriver } from '@mikro-orm/postgresql';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { GenericContainer, StartedTestContainer, Wait } from 'testcontainers';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  migrateOrCreateSchema,
  type MigrateOrCreateSchemaOrm
} from '../src/persistence/migrateOrCreateSchema';

// The entity a fresh `forklaunch init service records` ships, and the same
// entity after the developer adds a column.
const recordV1 = new EntitySchema({
  name: 'RecordsRecord',
  tableName: 'records_record',
  properties: {
    id: { type: 'uuid', primary: true },
    title: { type: 'text' }
  }
});
const recordV2 = new EntitySchema({
  name: 'RecordsRecord',
  tableName: 'records_record',
  properties: {
    id: { type: 'uuid', primary: true },
    title: { type: 'text' },
    body: { type: 'text', nullable: true }
  }
});
const note = new EntitySchema({
  name: 'RecordsNote',
  tableName: 'records_note',
  properties: {
    id: { type: 'uuid', primary: true },
    text: { type: 'text' }
  }
});

type MigrationList = { name: string; class: Constructor<Migration> }[];

function migration(statements: string[]): Constructor<Migration> {
  return class extends Migration {
    override async up() {
      for (const statement of statements) this.addSql(statement);
    }
  };
}

const silent = { log: () => undefined, warn: () => undefined };

describe('migrateOrCreateSchema (real Postgres)', () => {
  let container: StartedTestContainer;
  let host: string;
  let port: number;
  let databases = 0;

  const open = async (
    dbName: string,
    entities: EntitySchema[],
    migrationsList: MigrationList = [],
    schema?: string
  ) =>
    (await MikroORM.init({
      driver: PostgreSqlDriver,
      host,
      port,
      user: 'postgres',
      password: 'postgres',
      dbName,
      schema,
      entities,
      discovery: { warnWhenNoEntities: false },
      extensions: [Migrator],
      migrations: {
        tableName: 'mikro_orm_migrations_records',
        migrationsList,
        transactional: true,
        snapshot: false
      }
    })) as unknown as MikroORM & MigrateOrCreateSchemaOrm;

  const freshDatabase = async () => {
    const dbName = `fresh_${++databases}`;
    const admin = await open('postgres', []);
    await admin.em.getConnection().execute(`create database "${dbName}"`);
    await admin.close(true);
    return dbName;
  };

  const columns = async (orm: MikroORM, table: string, schema = 'public') =>
    (
      (await orm.em
        .getConnection()
        .execute(
          `select column_name from information_schema.columns where table_schema = ? and table_name = ? order by column_name`,
          [schema, table]
        )) as { column_name: string }[]
    ).map((row) => row.column_name);

  const executed = async (orm: MikroORM) =>
    (
      (await orm.em
        .getConnection()
        .execute(
          'select name from mikro_orm_migrations_records order by id'
        )) as { name: string }[]
    ).map((row) => row.name);

  beforeAll(async () => {
    container = await new GenericContainer('postgres:17')
      .withEnvironment({ POSTGRES_PASSWORD: 'postgres' })
      .withExposedPorts(5432)
      .withWaitStrategy(
        Wait.forLogMessage(/database system is ready to accept connections/, 2)
      )
      .start();
    host = container.getHost();
    port = container.getMappedPort(5432);
  }, 120_000);

  afterAll(async () => {
    await container?.stop();
  });

  it('creates the schema of a service with no migrations on an empty database, once', async () => {
    const dbName = await freshDatabase();
    const orm = await open(dbName, [recordV1]);
    const warnings: string[] = [];
    try {
      const first = await migrateOrCreateSchema(orm, {
        log: () => undefined,
        warn: (message) => warnings.push(message)
      });
      expect(first.action).toBe('created-schema');
      expect(first.drift).toBeUndefined();
      expect(await columns(orm, 'records_record')).toEqual(['id', 'title']);
      expect(warnings.join('\n')).toMatch(
        /creating the schema from the entities/
      );

      // The next deploy finds the tables and leaves them alone.
      const second = await migrateOrCreateSchema(orm, silent);
      expect(second.action).toBe('nothing-to-do');
      expect(second.drift).toBeUndefined();
    } finally {
      await orm.close(true);
    }
  });

  it('lets components that start together create the schema exactly once', async () => {
    const dbName = await freshDatabase();
    const orms = await Promise.all(
      [0, 1, 2, 3].map(() => open(dbName, [recordV1, note]))
    );
    try {
      const results = await Promise.all(
        orms.map((orm) => migrateOrCreateSchema(orm, silent))
      );
      expect(
        results.filter((result) => result.action === 'created-schema')
      ).toHaveLength(1);
      expect(await columns(orms[0], 'records_note')).toEqual(['id', 'text']);
    } finally {
      await Promise.all(orms.map((orm) => orm.close(true)));
    }
  });

  it('never creates anything when some of the tables already exist', async () => {
    const dbName = await freshDatabase();
    const before = await open(dbName, [recordV1]);
    await migrateOrCreateSchema(before, silent);
    await before.close(true);

    const orm = await open(dbName, [recordV1, note]);
    try {
      const result = await migrateOrCreateSchema(orm, silent);
      expect(result.action).toBe('nothing-to-do');
      expect(result.missingTables).toEqual(['records_note']);
      expect(await columns(orm, 'records_note')).toEqual([]);
    } finally {
      await orm.close(true);
    }
  });

  it('adopts the initial migration a developer adds after the schema was created, then applies later ones', async () => {
    const dbName = await freshDatabase();
    const bootstrap = await open(dbName, [recordV1]);
    expect((await migrateOrCreateSchema(bootstrap, silent)).action).toBe(
      'created-schema'
    );
    await bootstrap.em
      .getConnection()
      .execute(
        `insert into records_record (id, title) values ('00000000-0000-4000-8000-000000000001', 'kept')`
      );
    await bootstrap.close(true);

    // What `migrate:init` writes against an empty local database, followed
    // by a `migrate:create` for the new column.
    const migrationsList = [
      {
        name: 'Migration20261202000000',
        class: migration([
          `create table "records_record" ("id" uuid not null, "title" text not null, constraint "records_record_pkey" primary key ("id"));`
        ])
      },
      {
        name: 'Migration20261203000000',
        class: migration([
          `alter table "records_record" add column "body" text null;`
        ])
      }
    ];
    const orm = await open(dbName, [recordV2], migrationsList);
    try {
      const result = await migrateOrCreateSchema(orm, silent);
      expect(result.action).toBe('migrated');
      expect(result.adopted).toEqual(['Migration20261202000000']);
      expect(result.drift).toBeUndefined();
      expect(await executed(orm)).toEqual([
        'Migration20261202000000',
        'Migration20261203000000'
      ]);
      expect(await columns(orm, 'records_record')).toEqual([
        'body',
        'id',
        'title'
      ]);
      const rows = (await orm.em
        .getConnection()
        .execute('select title from records_record')) as { title: string }[];
      expect(rows).toEqual([{ title: 'kept' }]);

      // A third migration on a later deploy runs normally.
      const third = await migrateOrCreateSchema(orm, silent);
      expect(third.adopted).toEqual([]);
    } finally {
      await orm.close(true);
    }
  });

  it('refuses an initial migration whose tables only partly exist', async () => {
    const dbName = await freshDatabase();
    const bootstrap = await open(dbName, [recordV1]);
    await migrateOrCreateSchema(bootstrap, silent);
    await bootstrap.close(true);

    const orm = await open(
      dbName,
      [recordV1, note],
      [
        {
          name: 'Migration20261202000000',
          class: migration([
            `create table "records_record" ("id" uuid not null, "title" text not null, constraint "records_record_pkey" primary key ("id"));`,
            `create table "records_note" ("id" uuid not null, "text" text not null, constraint "records_note_pkey" primary key ("id"));`
          ])
        }
      ]
    );
    try {
      await expect(migrateOrCreateSchema(orm, silent)).rejects.toThrow(
        /some already exist \(records_record\) and some do not \(records_note\)/
      );
      expect(await executed(orm)).toEqual([]);
    } finally {
      await orm.close(true);
    }
  });

  it('runs the migrations of a fresh database normally', async () => {
    const dbName = await freshDatabase();
    const orm = await open(
      dbName,
      [recordV1],
      [
        {
          name: 'Migration20261202000000',
          class: migration([
            `create table "records_record" ("id" uuid not null, "title" text not null, constraint "records_record_pkey" primary key ("id"));`
          ])
        }
      ]
    );
    try {
      const result = await migrateOrCreateSchema(orm, silent);
      expect(result).toMatchObject({ action: 'migrated', adopted: [] });
      expect(await executed(orm)).toEqual(['Migration20261202000000']);
    } finally {
      await orm.close(true);
    }
  });

  it('warns, without applying it, when the database drifts from the entities', async () => {
    const dbName = await freshDatabase();
    const bootstrap = await open(dbName, [recordV1]);
    await migrateOrCreateSchema(bootstrap, silent);
    await bootstrap.close(true);

    const orm = await open(dbName, [recordV2]);
    try {
      const result = await migrateOrCreateSchema(orm, silent);
      expect(result.drift).toMatch(/add (column )?"body"/);
      expect(await columns(orm, 'records_record')).toEqual(['id', 'title']);
    } finally {
      await orm.close(true);
    }
  });

  it('creates the schema in the per-app schema of a shared database', async () => {
    const dbName = await freshDatabase();
    const other = await open(dbName, [recordV1], [], 'app_other');
    await migrateOrCreateSchema(other, silent);
    await other.close(true);

    // Another app's identically named table does not count as this app's.
    const orm = await open(dbName, [recordV1], [], 'app_records');
    try {
      expect((await migrateOrCreateSchema(orm, silent)).action).toBe(
        'created-schema'
      );
      expect(await columns(orm, 'records_record', 'app_records')).toEqual([
        'id',
        'title'
      ]);
      expect(await columns(orm, 'records_record', 'public')).toEqual([]);
    } finally {
      await orm.close(true);
    }
  });
});

describe('migrateOrCreateSchema (libSQL)', () => {
  let directory: string;

  beforeAll(() => {
    directory = mkdtempSync(path.join(tmpdir(), 'fl-schema-'));
  });
  afterAll(() => {
    rmSync(directory, { recursive: true, force: true });
  });

  const open = async (
    file: string,
    entities: EntitySchema[],
    migrationsList: MigrationList = []
  ) =>
    (await MikroORM.init({
      driver: LibSqlDriver,
      dbName: path.join(directory, file),
      entities,
      extensions: [Migrator],
      migrations: {
        tableName: 'mikro_orm_migrations_records',
        migrationsList,
        snapshot: false
      }
    })) as unknown as MikroORM & MigrateOrCreateSchemaOrm;

  it('creates the schema, then adopts the initial migration added later', async () => {
    const bootstrap = await open('a.db', [recordV1]);
    expect((await migrateOrCreateSchema(bootstrap, silent)).action).toBe(
      'created-schema'
    );
    expect((await migrateOrCreateSchema(bootstrap, silent)).action).toBe(
      'nothing-to-do'
    );
    await bootstrap.close(true);

    const orm = await open(
      'a.db',
      [recordV2],
      [
        {
          name: 'Migration20261202000000',
          class: migration([
            'create table `records_record` (`id` text not null, `title` text not null, primary key (`id`));'
          ])
        },
        {
          name: 'Migration20261203000000',
          class: migration([
            'alter table `records_record` add column `body` text null;'
          ])
        }
      ]
    );
    try {
      const result = await migrateOrCreateSchema(orm, silent);
      expect(result.adopted).toEqual(['Migration20261202000000']);
      expect(result.drift).toBeUndefined();
    } finally {
      await orm.close(true);
    }
  });
});
