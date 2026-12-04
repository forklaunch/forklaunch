#!/usr/bin/env bash
# A freshly scaffolded service must work on its first deploy without anyone
# running `migrate:init` (which needs a live database).
#
# On 2026-12-02 a fresh `forklaunch init service records -d postgresql`
# deployed, then every request failed with `relation "records_record" does not
# exist`: the service had no migrations-postgresql/ folder, and the generated
# production migrate step had nothing to run.
#
# This deploys nothing. It scaffolds an application with a Postgres service,
# installs and builds it against this checkout's @forklaunch/core, runs the
# production bundler embedded in the generated Dockerfile, and then runs the
# bundled production/migrate.mjs against a Postgres container, as the platform
# does before starting the service:
#   1. first deploy, no migrations: the schema is created from the entities,
#      and the built service writes and reads a record through its API;
#   2. a second deploy leaves the schema alone;
#   3. the developer then runs `migrate:init` and `migrate:create` (for a new
#      column) against a local database; the next deploy adopts the initial
#      migration, applies the new one, and keeps the data.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
export FORKLAUNCH_SKIP_FORMAT=1
FORKLAUNCH_CLI="${FORKLAUNCH_CLI:-}"
run_cli() {
    if [ -n "$FORKLAUNCH_CLI" ]; then
        "$FORKLAUNCH_CLI" "$@"
    else
        cargo run --quiet --manifest-path "$REPO_ROOT/cli/Cargo.toml" --release -- "$@"
    fi
}

OUT="$SCRIPT_DIR/output/fresh-service-first-migrate"
PG="fl-fresh-migrate-$$"
SERVER_PID=
cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null || true
    docker rm -f "$PG" >/dev/null 2>&1 || true
    if [ "${FORKLAUNCH_KEEP_FIXTURE:-0}" != 1 ]; then rm -rf "$OUT"; fi
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT"

# --- @forklaunch/core from this checkout --------------------------------------
# The migrate step calls core's migrateOrCreateSchema, so the application has
# to run against this checkout's core rather than the published one.
(
    cd "$REPO_ROOT/framework"
    pnpm install --frozen-lockfile >/dev/null
    pnpm --filter '@forklaunch/core...' build >/dev/null
)
CORE_LIB="$REPO_ROOT/framework/core/lib"
[ -f "$CORE_LIB/persistence/index.mjs" ] || fail "core did not build"

# --- Scaffold -------------------------------------------------------------------
cd "$OUT"
run_cli init application fresh-app -p fresh-app -o src/modules -d postgresql -f prettier -l oxlint -v zod -F express -r node -t vitest -D 'Fresh service' -A ForkLaunch -L MIT
run_cli init service records -d postgresql -p fresh-app/src/modules -D 'Records'
APP="$OUT/fresh-app"
SERVICE="$APP/src/modules/records"
[ -d "$SERVICE/persistence/entities" ] || fail "no records service at $SERVICE"
if ls -d "$SERVICE"/migrations* >/dev/null 2>&1; then
    fail "a fresh service already ships migrations; this test assumes it does not"
fi

# The image installs and builds in the modules workspace; so does this.
WORKSPACE="$APP/src/modules"
cd "$WORKSPACE"
pnpm install >/dev/null
# Swap in the local core build. Remove before copying: the installed files are
# hard links into the shared pnpm store, which must not be edited in place.
found=0
for installed in node_modules/.pnpm/@forklaunch+core@*/node_modules/@forklaunch/core; do
    [ -d "$installed" ] || continue
    rm -rf "$installed/lib"
    cp -R "$CORE_LIB" "$installed/lib"
    found=1
done
[ "$found" = 1 ] || fail "@forklaunch/core is not installed in the application"

DOCKERFILE="$APP/Dockerfile"
[ -f "$APP/Dockerfile.typescript" ] && DOCKERFILE="$APP/Dockerfile.typescript"
[ -f "$DOCKERFILE" ] || fail "no generated Dockerfile"

# Compile, then bundle exactly as the image does, with the bundler and plan
# the generated Dockerfile embeds.
build_production() {
    (cd "$WORKSPACE" && pnpm run build >/dev/null)
    node "$SCRIPT_DIR/fixtures/production_bundle.mjs" "$DOCKERFILE" "$APP"
    [ -f "$SERVICE/production/migrate.mjs" ] || fail "no production/migrate.mjs"
}
build_production

# --- Database -------------------------------------------------------------------
docker run -d --rm --name "$PG" -e POSTGRES_PASSWORD=postgres -p 127.0.0.1::5432 postgres:17 >/dev/null
until docker exec "$PG" pg_isready -U postgres -q 2>/dev/null; do sleep 1; done
# pg_isready answers during the image's init restart; wait for a real query.
until docker exec "$PG" psql -U postgres -tAc 'select 1' >/dev/null 2>&1; do sleep 1; done
PG_PORT="$(docker port "$PG" 5432/tcp | head -1 | sed 's/.*://')"
docker exec "$PG" psql -U postgres -qc 'create database records_prod' -c 'create database records_dev'
psql_prod() { docker exec "$PG" psql -U postgres -d records_prod -tAc "$1"; }

# The service's own environment, pointed at the container.
service_env() {
    set -a
    # shellcheck disable=SC1091
    [ -f "$SERVICE/.env.local" ] && . "$SERVICE/.env.local"
    set +a
    export DB_HOST=127.0.0.1 DB_PORT="$PG_PORT" DB_USER=postgres DB_PASSWORD=postgres
    export DB_SSL=false DB_SCHEMA=public NODE_ENV=production
    export ENCRYPTION_KEY="${ENCRYPTION_KEY:-fresh-service-test-key-not-a-secret}"
    unset DOTENV_FILE_PATH
}

migrate_prod() {
    (cd "$SERVICE" && service_env && export DB_NAME=records_prod &&
        node --enable-source-maps production/migrate.mjs) 2>&1 | tee "$OUT/migrate.log"
}

# --- 1. First deploy: no migrations ------------------------------------------
migrate_prod
grep -q 'creating the schema from the entities' "$OUT/migrate.log" ||
    fail "the first migrate did not create the schema"
[ "$(psql_prod "select count(*) from information_schema.tables where table_schema='public' and table_name='records_record'")" = 1 ] ||
    fail "records_record was not created"
echo 'PASS first deploy creates the schema from the entities'

# The built service writes and reads through its API.
SVC_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
(
    cd "$SERVICE" && service_env && export DB_NAME=records_prod HOST=127.0.0.1 PORT="$SVC_PORT" &&
        exec node --enable-source-maps production/server.mjs
) >"$OUT/server.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 60); do
    curl -fsS "http://127.0.0.1:$SVC_PORT/health" >/dev/null 2>&1 && break
    kill -0 "$SERVER_PID" 2>/dev/null || { cat "$OUT/server.log"; fail "the service exited"; }
    sleep 1
done
curl -fsS "http://127.0.0.1:$SVC_PORT/health" >/dev/null || { cat "$OUT/server.log"; fail "the service never became healthy"; }
curl -fsS -X POST -H 'content-type: application/json' -d '{"message":"first deploy"}' \
    "http://127.0.0.1:$SVC_PORT/records" >/dev/null || { cat "$OUT/server.log"; fail "POST /records failed"; }
kill "$SERVER_PID"; wait "$SERVER_PID" 2>/dev/null || true; SERVER_PID=
[ "$(psql_prod "select message from records_record")" = 'first deploy' ] ||
    fail "the record was not written"
echo 'PASS the service writes to the schema it created'

# --- 2. Second deploy: nothing to do ------------------------------------------
migrate_prod
if grep -q 'creating the schema' "$OUT/migrate.log"; then fail "the second migrate recreated the schema"; fi
echo 'PASS a second deploy leaves the schema alone'

# --- 3. The developer adds migrations later ------------------------------------
# migrate:init against an empty local database, then a new column and
# migrate:create, as the generated scripts do.
dev_migrate() {
    (cd "$SERVICE" && service_env && export DB_NAME=records_dev && pnpm run "$1" >/dev/null)
}
dev_migrate migrate:init
dev_migrate migrate:up
ENTITY="$(ls "$SERVICE"/persistence/entities/*.entity.ts | head -1)"
node - "$ENTITY" <<'JS'
const fs = require('node:fs');
const file = process.argv[2];
const source = fs.readFileSync(file, 'utf8');
// One optional text column, declared next to the template's `message`.
const next = source.replace(/(\n(\s*)message: [^\n]*\n)/, (line, _all, indent) =>
  `${line}${indent}note: fp.string().nullable().compliance('none'),\n`);
if (next === source) throw new Error(`could not add a column to ${file}`);
fs.writeFileSync(file, next);
JS
dev_migrate migrate:create
[ "$(ls "$SERVICE"/migrations-postgresql/Migration*.ts | wc -l | tr -d ' ')" = 2 ] ||
    fail "expected an initial and a follow-up migration"

build_production
migrate_prod
grep -q 'recorded it as executed without running it' "$OUT/migrate.log" ||
    fail "the initial migration was not adopted"
[ "$(psql_prod "select count(*) from information_schema.columns where table_name='records_record' and column_name='note'")" = 1 ] ||
    fail "the follow-up migration did not run"
[ "$(psql_prod "select count(*) from mikro_orm_migrations_records")" = 2 ] ||
    fail "both migrations should be recorded"
[ "$(psql_prod "select message from records_record")" = 'first deploy' ] ||
    fail "the data did not survive"
echo 'PASS later migrations apply on top of a schema created from the entities'
