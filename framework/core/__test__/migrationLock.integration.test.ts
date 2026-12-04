import { MikroORM } from '@mikro-orm/core';
import { Migration, Migrator } from '@mikro-orm/migrations';
import { PostgreSqlDriver } from '@mikro-orm/postgresql';
import { GenericContainer, StartedTestContainer, Wait } from 'testcontainers';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { runMigrationsWithLock } from '../src/persistence/migrationLock';

// Several tables so the unlocked race is wide enough to lose reliably.
const TABLES = ['invitation', 'organization', 'role', 'permission', 'session'];

function migrationClass(index: number) {
  const table = TABLES[index];
  return class extends Migration {
    override async up() {
      this.addSql(
        `create table "${table}" ("id" uuid primary key, "name" text not null);`
      );
    }
  };
}

const migrationsList = TABLES.map((table, index) => ({
  name: `Migration0000000000000${index}`,
  class: migrationClass(index)
}));

describe('runMigrationsWithLock (real Postgres)', () => {
  let container: StartedTestContainer;
  let host: string;
  let port: number;
  const open = async (dbName: string) =>
    MikroORM.init({
      driver: PostgreSqlDriver,
      host,
      port,
      user: 'postgres',
      password: 'postgres',
      dbName,
      entities: [],
      discovery: { warnWhenNoEntities: false },
      extensions: [Migrator],
      migrations: {
        tableName: 'mikro_orm_migrations_iam',
        migrationsList,
        transactional: true
      }
    });

  const createDatabase = async (dbName: string) => {
    const admin = await open('postgres');
    await admin.em.getConnection().execute(`create database "${dbName}"`);
    await admin.close(true);
  };

  const tablesIn = async (orm: Awaited<ReturnType<typeof open>>) =>
    (
      (await orm.em
        .getConnection()
        .execute(
          `select table_name from information_schema.tables where table_schema = 'public' order by table_name`
        )) as { table_name: string }[]
    ).map((row) => row.table_name);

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

  it('lets concurrent migrators share one fresh database and applies the schema once', async () => {
    await createDatabase('fresh_race');
    // Distinct ORMs, each with its own pool: what separate processes look like.
    const orms = await Promise.all(
      Array.from({ length: 6 }, () => open('fresh_race'))
    );
    try {
      await Promise.all(orms.map((orm) => runMigrationsWithLock(orm)));

      const tables = await tablesIn(orms[0]);
      expect(tables).toEqual(
        expect.arrayContaining([...TABLES, 'mikro_orm_migrations_iam'])
      );
      const executed = (await orms[0].em
        .getConnection()
        .execute(
          `select name from "mikro_orm_migrations_iam" order by name`
        )) as { name: string }[];
      expect(executed.map((row) => row.name)).toEqual(
        migrationsList.map((m) => m.name)
      );
    } finally {
      await Promise.all(orms.map((orm) => orm.close(true)));
    }
  }, 120_000);

  it('is a no-op for a second start once the schema exists', async () => {
    const orm = await open('fresh_race');
    try {
      await runMigrationsWithLock(orm);
      const executed = (await orm.em
        .getConnection()
        .execute(
          `select count(*)::int as n from "mikro_orm_migrations_iam"`
        )) as {
        n: number;
      }[];
      expect(executed[0].n).toBe(TABLES.length);
    } finally {
      await orm.close(true);
    }
  }, 60_000);

  it('releases the lock when the migration fails, so the next starter can run', async () => {
    await createDatabase('fails_once');
    const orm = await open('fails_once');
    try {
      await expect(
        runMigrationsWithLock(orm, {
          run: async () => {
            throw new Error('boom');
          }
        })
      ).rejects.toThrow('boom');
      await runMigrationsWithLock(orm);
      expect(await tablesIn(orm)).toEqual(expect.arrayContaining(TABLES));
    } finally {
      await orm.close(true);
    }
  }, 60_000);

  it('serialises on a shared lock name: the second run starts after the first ends', async () => {
    await createDatabase('ordering');
    const [a, b] = await Promise.all([open('ordering'), open('ordering')]);
    const events: string[] = [];
    try {
      const slow = runMigrationsWithLock(a, {
        run: async () => {
          events.push('a:start');
          await new Promise((resolve) => setTimeout(resolve, 500));
          events.push('a:end');
        }
      });
      // Let `a` take the lock first.
      await new Promise((resolve) => setTimeout(resolve, 150));
      const fast = runMigrationsWithLock(b, {
        run: async () => {
          events.push('b:start');
        }
      });
      await Promise.all([slow, fast]);
      expect(events).toEqual(['a:start', 'a:end', 'b:start']);
    } finally {
      await Promise.all([a.close(true), b.close(true)]);
    }
  }, 60_000);

  it('runs the migrator directly on a non-Postgres platform', async () => {
    let ran = false;
    await runMigrationsWithLock(
      {
        em: {
          getConnection: () => {
            throw new Error('must not touch the connection');
          },
          getPlatform: () => ({ getDefaultSchemaName: () => undefined })
        }
      },
      {
        run: async () => {
          ran = true;
        }
      }
    );
    expect(ran).toBe(true);
  });
});
