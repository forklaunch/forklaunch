#!/bin/bash
# `init service --database none`: no ORM code, no mikro-orm config, no
# database in the manifest or compose, and it still builds. Without
# --database and without a terminal, init service refuses and lists choices.
FL="${FORKLAUNCH_CLI:-cargo run --release}"
set -e

rm -rf output/no-database && mkdir -p output/no-database && cd output/no-database

RUST_BACKTRACE=1 $FL init application nodb-app -p . -o src/modules -d none \
  -f biome -l oxlint -v zod -F express -r node -t vitest \
  -D "No database app" -A "Test Author" -L "MIT" -m

set +e
OUT=$($FL init service plain -p . -D "Plain" </dev/null 2>&1)
STATUS=$?
set -e
[ "$STATUS" -ne 0 ] || { echo "[ERROR] init service without --database succeeded"; exit 1; }
echo "$OUT" | grep -q "missing --database; choose one of: none," \
  || { echo "[ERROR] missing-database error did not list choices: $OUT"; exit 1; }

RUST_BACKTRACE=1 $FL init service plain -p . --database none -D "Plain"

SVC=src/modules/plain
for gone in mikro-orm.config.ts persistence scripts/enforce-retention.ts; do
  [ ! -e "$SVC/$gone" ] || { echo "[ERROR] $gone generated without a database"; exit 1; }
done
if grep -rq "mikro-orm\|EntityManager" "$SVC" --include=*.ts --include=package.json \
  --exclude-dir=node_modules; then
  echo "[ERROR] ORM reference generated without a database"; exit 1
fi
if awk '/name = "plain"/,/^\[\[projects\]\]$/' .forklaunch/manifest.toml | grep -q '^database'; then
  echo "[ERROR] manifest declares a database for plain"; exit 1
fi
if grep -q "postgresql" docker-compose.yaml; then
  echo "[ERROR] compose has a local database"; exit 1
fi

(cd src/modules && pnpm install)
(cd "$SVC" && pnpm run build)
echo "Test Passed!"
