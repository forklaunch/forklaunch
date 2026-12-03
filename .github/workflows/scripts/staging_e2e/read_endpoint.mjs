// Make a freshly scaffolded service's GET endpoint read the newest row from
// its table, so the staging e2e probe proves a database read as well as the
// write POST already does. The template GET answers a constant.
//
//   node read_endpoint.mjs SERVICE_DIR
import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const service = process.argv[2];
if (!service) throw new Error('usage: read_endpoint.mjs SERVICE_DIR');
const name = path.basename(path.resolve(service));
const table = `${name.replace(/-/g, '_')}_record`;
const controllers = path.join(service, 'api', 'controllers');
const file = readdirSync(controllers)
  .filter((entry) => entry.endsWith('.controller.ts') && !entry.startsWith('compliance'))
  .map((entry) => path.join(controllers, entry))[0];
if (!file) throw new Error(`no controller in ${controllers}`);

const source = readFileSync(file, 'utf8');
const constant = /res\.status\(200\)\.json\(\{\s*message: '[^']*'\s*\}\);/;
if (!constant.test(source)) {
  throw new Error(`${file}: the template GET handler changed; update read_endpoint.mjs`);
}
const next = source.replace(
  constant,
  `const em = scopeFactory().resolve(tokens.EntityMgr);
    const rows = (await em
      .getConnection()
      .execute(
        'select message from ${table} order by created_at desc limit 1'
      )) as { message: string }[];
    res.status(200).json({ message: rows[0]?.message ?? '' });`
);
writeFileSync(file, next);
console.log(`[staging-e2e] ${path.relative(process.cwd(), file)}: GET reads the newest ${table} row`);
