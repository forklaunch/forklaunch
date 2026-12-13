// Run from blueprint after installing its locked dependencies. Only an isolated
// test service on loopback or a disposable private Unix socket is supported.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { createRequire } from 'node:module';
import { resolve, isAbsolute } from 'node:path';
import { pathToFileURL } from 'node:url';
import {
  setupTenantFilter,
  bindTenantFilter,
  MissingTenantContextError
} from '../../framework/core/src/persistence/tenantFilter.ts';

const req = createRequire(resolve('iam-base/package.json'));
const { EntitySchema, MikroORM } = await import(
  pathToFileURL(req.resolve('@mikro-orm/postgresql'))
);
const socket = process.argv[2];
if (socket && (!isAbsolute(socket) || !socket.startsWith('/')))
  throw new Error('Expected an absolute Unix socket directory');
const table = 'fl_scope_' + randomUUID().replaceAll('-', '');
const Document = new EntitySchema({
  name: 'ScopeRecord',
  tableName: table,
  properties: {
    id: { type: 'number', primary: true },
    organizationId: { type: 'string' },
    label: { type: 'string' }
  }
});
const orm = await MikroORM.init({
  entities: [Document],
  host: socket || '127.0.0.1',
  port: 55432,
  dbName: 'forklaunch_check',
  user: 'fl_test',
  password: 'local_fixture_only',
  pool: { min: 0, max: 2 },
  discovery: { warnWhenNoEntities: true }
});
const db = orm.em.getConnection();
const fork = (id) => {
  const em = orm.em.fork();
  if (id) bindTenantFilter(em, id);
  return em;
};
let created = false;
try {
  await db.execute(
    'create table "' +
      table +
      '" (id int primary key, organization_id text not null, label text not null)'
  );
  created = true;
  await db.execute('insert into "' + table + '" values (1,?,?),(2,?,?)', [
    'a',
    'first',
    'b',
    'second'
  ]);
  setupTenantFilter(orm);
  await assert.rejects(fork().find(Document, {}), MissingTenantContextError);
  const [a, b] = await Promise.all([
    fork('a').find(Document, {}),
    fork('b').find(Document, {})
  ]);
  assert.deepEqual(
    a.map((x) => x.label),
    ['first']
  );
  assert.deepEqual(
    b.map((x) => x.label),
    ['second']
  );
  assert.equal(await fork('a').findOne(Document, { id: 2 }), null);
  assert.equal(
    await fork('a').nativeUpdate(Document, { id: 2 }, { label: 'edited' }),
    0
  );
  assert.equal(
    await fork('a').nativeUpdate(Document, { id: 1 }, { label: 'changed' }),
    1
  );
  assert.equal(
    (await fork('a').findOneOrFail(Document, { id: 1 })).label,
    'changed'
  );
  assert.equal(
    (await fork('b').findOneOrFail(Document, { id: 2 })).label,
    'second'
  );
  console.log('8 PostgreSQL tenant assertions passed on synthetic records.');
} finally {
  try {
    if (created) await db.execute('drop table "' + table + '"');
  } finally {
    await orm.close(true);
  }
}
